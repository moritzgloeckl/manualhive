//! Pages (first-class: text, word boxes, language), their error/status codes
//! and the document table of contents. Written by the ingest pipeline, read by
//! search (re)indexing and the viewer.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, Json, NOW_MS, Result, found};

/// One word with its box, coordinates normalized to 0..1 of the page
/// (origin top-left).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordBox {
    #[serde(rename = "t")]
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Page {
    pub id: i64,
    pub document_id: i64,
    /// 1-based
    pub page_no: i64,
    pub text: String,
    pub words: Vec<WordBox>,
    /// ISO 639-1 code, if detected
    pub lang: Option<String>,
    pub has_text_layer: bool,
    pub ocr: bool,
    pub width_pt: Option<f64>,
    pub height_pt: Option<f64>,
}

/// Page content produced by extraction / OCR.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageInput {
    pub page_no: i64,
    pub text: String,
    pub words: Vec<WordBox>,
    pub lang: Option<String>,
    pub has_text_layer: bool,
    pub ocr: bool,
    pub width_pt: Option<f64>,
    pub height_pt: Option<f64>,
}

/// A code found on a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Code {
    pub raw: String,
    pub normalized: String,
}

/// A TOC entry as written by extraction (flat, depth-first order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocInput {
    pub level: i64,
    pub title: String,
    pub page_no: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TocEntry {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub ord: i64,
    pub level: i64,
    pub title: String,
    pub page_no: Option<i64>,
}

const COLS: &str =
    "id, document_id, page_no, text, words, lang, has_text_layer, ocr, width_pt, height_pt";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Page> {
    Ok(Page {
        id: r.get(0)?,
        document_id: r.get(1)?,
        page_no: r.get(2)?,
        text: r.get(3)?,
        words: r.get::<_, Json<Vec<WordBox>>>(4)?.0,
        lang: r.get(5)?,
        has_text_layer: r.get(6)?,
        ocr: r.get(7)?,
        width_pt: r.get(8)?,
        height_pt: r.get(9)?,
    })
}

/// Inserts or replaces one page of a document (keyed by page number) and
/// returns its row id. Re-processing a page keeps its id; its codes are cleared
/// (write them again with [`set_codes`]).
pub fn upsert(conn: &Connection, document_id: i64, p: &PageInput) -> Result<i64> {
    if p.page_no < 1 {
        return Err(DbError::Invalid("page_no starts at 1".into()));
    }
    // Every page text is stored clean (hyphenation markers joined, control
    // characters dropped, NFC): extraction, OCR and imports alike.
    let text = manualhive_core::clean_text(&p.text);
    let cleaned: Vec<_>;
    let words = if p
        .words
        .iter()
        .any(|w| manualhive_core::clean_text(&w.text) != w.text)
    {
        cleaned = p
            .words
            .iter()
            .map(|w| {
                let mut w = w.clone();
                w.text = manualhive_core::clean_text(&w.text).into_owned();
                w
            })
            .collect();
        serde_json::to_string(&cleaned)?
    } else {
        serde_json::to_string(&p.words)?
    };
    let id: i64 = conn.query_row(
        &format!(
            "INSERT INTO pages (document_id, page_no, text, words, lang, has_text_layer, ocr,
                 width_pt, height_pt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (document_id, page_no) DO UPDATE SET
                 text = excluded.text, words = excluded.words, lang = excluded.lang,
                 has_text_layer = excluded.has_text_layer, ocr = excluded.ocr,
                 width_pt = excluded.width_pt, height_pt = excluded.height_pt,
                 updated_at = {NOW_MS}
             RETURNING id"
        ),
        params![
            document_id,
            p.page_no,
            text.as_ref(),
            words,
            p.lang,
            p.has_text_layer,
            p.ocr,
            p.width_pt,
            p.height_pt,
        ],
        |r| r.get(0),
    )?;
    conn.execute("DELETE FROM codes WHERE page_id = ?1", [id])?;
    // Annotations of the page follow its new text.
    let annotated: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM annotations WHERE document_id = ?1 AND page_no = ?2)",
        )?
        .query_row((document_id, p.page_no), |r| r.get(0))?;
    if annotated {
        let stored: Json<Vec<WordBox>> =
            conn.query_row("SELECT words FROM pages WHERE id = ?1", [id], |r| r.get(0))?;
        crate::annotations::reanchor_page(conn, document_id, p.page_no, &stored.0)?;
    }
    Ok(id)
}

/// Sets only the language of a page (language detection runs after extraction).
pub fn set_lang(conn: &Connection, page_id: i64, lang: Option<&str>) -> Result<()> {
    crate::affected(
        conn.execute(
            &format!("UPDATE pages SET lang = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            params![page_id, lang],
        )?,
        "page",
    )
}

/// Language state of one page (for neighbour smoothing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLangRow {
    pub id: i64,
    pub page_no: i64,
    /// Whether the page has any non-whitespace text.
    pub has_text: bool,
    pub lang: Option<String>,
}

/// Language state of every page of a document, in page order.
pub fn languages(conn: &Connection, document_id: i64) -> Result<Vec<PageLangRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, page_no, length(trim(text, ' ' || char(9, 10, 13, 12))) > 0, lang
         FROM pages WHERE document_id = ?1 ORDER BY page_no",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok(PageLangRow {
            id: r.get(0)?,
            page_no: r.get(1)?,
            has_text: r.get(2)?,
            lang: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A run of consecutive pages in one language (`lang` `None`: unknown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LangRun {
    pub lang: Option<String>,
    /// First and last page (1-based, inclusive).
    pub from: i64,
    pub to: i64,
}

/// The language map of a document ("DE p. 1–42, EN p. 43–84"): runs of
/// consecutive extracted pages with the same language, in page order.
pub fn language_map(conn: &Connection, document_id: i64) -> Result<Vec<LangRun>> {
    let mut out: Vec<LangRun> = Vec::new();
    for r in languages(conn, document_id)? {
        match out.last_mut() {
            Some(last) if last.lang == r.lang && last.to + 1 == r.page_no => last.to = r.page_no,
            _ => out.push(LangRun {
                lang: r.lang,
                from: r.page_no,
                to: r.page_no,
            }),
        }
    }
    Ok(out)
}

/// Text of the first `pages` pages joined by blank lines, cut to `max_chars`
/// (Inbox suggestions; does not load word boxes).
pub fn first_text(
    conn: &Connection,
    document_id: i64,
    pages: i64,
    max_chars: usize,
) -> Result<String> {
    let mut stmt = conn.prepare_cached(
        "SELECT text FROM pages WHERE document_id = ?1 AND page_no <= ?2 ORDER BY page_no",
    )?;
    let mut out = String::new();
    for text in stmt.query_map((document_id, pages), |r| r.get::<_, String>(0))? {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&text?);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    Ok(out.chars().take(max_chars).collect())
}

pub fn get(conn: &Connection, document_id: i64, page_no: i64) -> Result<Page> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM pages WHERE document_id = ?1 AND page_no = ?2"),
            (document_id, page_no),
            from_row,
        ),
        "page",
    )
}

pub fn list(conn: &Connection, document_id: i64) -> Result<Vec<Page>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM pages WHERE document_id = ?1 ORDER BY page_no"
    ))?;
    let rows = stmt.query_map([document_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Number of stored pages of a document.
pub fn count(conn: &Connection, document_id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM pages WHERE document_id = ?1",
        [document_id],
        |r| r.get(0),
    )?)
}

/// Removes pages beyond `page_count` (after a re-extraction found fewer pages).
pub fn truncate(conn: &Connection, document_id: i64, page_count: i64) -> Result<usize> {
    // Annotations of removed pages are kept, marked approximate.
    crate::annotations::mark_beyond(conn, document_id, page_count)?;
    Ok(conn.execute(
        "DELETE FROM pages WHERE document_id = ?1 AND page_no > ?2",
        (document_id, page_count),
    )?)
}

/// Replaces the codes of a page.
pub fn set_codes(conn: &Connection, page_id: i64, codes: &[Code]) -> Result<()> {
    conn.execute("DELETE FROM codes WHERE page_id = ?1", [page_id])?;
    let mut stmt =
        conn.prepare("INSERT INTO codes (page_id, raw, normalized) VALUES (?1, ?2, ?3)")?;
    for c in codes {
        stmt.execute((page_id, &c.raw, &c.normalized))?;
    }
    Ok(())
}

pub fn codes(conn: &Connection, page_id: i64) -> Result<Vec<Code>> {
    let mut stmt =
        conn.prepare("SELECT raw, normalized FROM codes WHERE page_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([page_id], |r| {
        Ok(Code {
            raw: r.get(0)?,
            normalized: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `(document_id, page_no)` of pages carrying a normalized code.
pub fn find_code(conn: &Connection, normalized: &str) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT p.document_id, p.page_no FROM codes c
         JOIN pages p ON p.id = c.page_id
         WHERE c.normalized = ?1 ORDER BY p.document_id, p.page_no",
    )?;
    let rows = stmt.query_map([normalized], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces a document's TOC. Entries come flat in document order with a
/// nesting level; parents are derived from the levels.
pub fn set_toc(conn: &Connection, document_id: i64, entries: &[TocInput]) -> Result<()> {
    conn.execute(
        "DELETE FROM toc_entries WHERE document_id = ?1",
        [document_id],
    )?;
    let mut stmt = conn.prepare(
        "INSERT INTO toc_entries (document_id, parent_id, ord, level, title, page_no)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    // Stack of (level, id) of open ancestors.
    let mut stack: Vec<(i64, i64)> = Vec::new();
    for (ord, e) in entries.iter().enumerate() {
        let level = e.level.max(0);
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            stack.pop();
        }
        let parent = stack.last().map(|(_, id)| *id);
        stmt.execute(params![
            document_id,
            parent,
            ord as i64,
            level,
            e.title,
            e.page_no.filter(|p| *p >= 1),
        ])?;
        stack.push((level, conn.last_insert_rowid()));
    }
    Ok(())
}

pub fn toc(conn: &Connection, document_id: i64) -> Result<Vec<TocEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, parent_id, ord, level, title, page_no FROM toc_entries
         WHERE document_id = ?1 ORDER BY ord",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok(TocEntry {
            id: r.get(0)?,
            parent_id: r.get(1)?,
            ord: r.get(2)?,
            level: r.get(3)?,
            title: r.get(4)?,
            page_no: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A page with everything the search index needs (see `manualhive reindex`).
#[derive(Debug, Clone, PartialEq)]
pub struct IndexPage {
    pub page_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub space_id: i64,
    pub lang: Option<String>,
    pub text: String,
    /// Whether the text comes from OCR (a change of this flag always comes
    /// with the text it describes, so the `text` trigger re-queues the page).
    pub ocr: bool,
    /// Devices the document is linked to (empty for Inbox documents).
    pub device_ids: Vec<i64>,
    /// Normalized codes on the page.
    pub codes: Vec<String>,
    /// The page's searchable AI text (hidden text left out).
    pub ai: Vec<crate::ai_text::AiIndexText>,
}

/// Visits every page for (re)indexing, in `(document_id, page_no)` order.
/// `document_id` limits the walk to one document.
pub fn for_each_index_page(
    conn: &Connection,
    document_id: Option<i64>,
    f: impl FnMut(IndexPage) -> Result<()>,
) -> Result<()> {
    walk_index_pages(conn, document_id, None, f)
}

/// The index entry of one page, `None` when the page does not exist.
pub fn index_page(conn: &Connection, document_id: i64, page_no: i64) -> Result<Option<IndexPage>> {
    let mut out = None;
    walk_index_pages(conn, Some(document_id), Some(page_no), |p| {
        out = Some(p);
        Ok(())
    })?;
    Ok(out)
}

fn walk_index_pages(
    conn: &Connection,
    document_id: Option<i64>,
    page_no: Option<i64>,
    mut f: impl FnMut(IndexPage) -> Result<()>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT p.id, p.document_id, p.page_no, d.space_id, p.lang, p.text,
                (SELECT group_concat(dd.device_id) FROM device_documents dd
                  WHERE dd.document_id = p.document_id),
                (SELECT json_group_array(c.normalized) FROM codes c WHERE c.page_id = p.id),
                p.ocr, {}, {}, {}
         FROM pages p JOIN documents d ON d.id = p.document_id
         WHERE (?1 IS NULL OR p.document_id = ?1) AND (?2 IS NULL OR p.page_no = ?2)
         ORDER BY p.document_id, p.page_no",
        crate::ai_text::INDEX_PAGE_ROWS_SQL,
        crate::ai_text::INDEX_OUTLINE_ROWS_SQL,
        crate::ai_figures::INDEX_FIGURE_ROWS_SQL
    ))?;
    let mut rows = stmt.query(params![document_id, page_no])?;
    while let Some(r) = rows.next()? {
        let devices: Option<String> = r.get(6)?;
        let device_ids = devices
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<i64>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| DbError::Invalid(e.to_string()))?;
        f(IndexPage {
            page_id: r.get(0)?,
            document_id: r.get(1)?,
            page_no: r.get(2)?,
            space_id: r.get(3)?,
            lang: r.get(4)?,
            text: r.get(5)?,
            ocr: r.get(8)?,
            device_ids,
            codes: r.get::<_, Json<Vec<String>>>(7)?.0,
            ai: crate::ai_text::index_texts(
                &r.get::<_, String>(9)?,
                &r.get::<_, String>(10)?,
                &r.get::<_, String>(11)?,
            )?,
        })?;
    }
    Ok(())
}

/// Settings key: the [`manualhive_core::TEXT_CLEAN_VERSION`] stored page
/// text was last cleaned with.
pub const TEXT_CLEAN_KEY: &str = "text_clean_version";

/// Pages cleaned per transaction by [`clean_stored`].
const CLEAN_BATCH: i64 = 500;

/// Cleans stored page text and word boxes written before the current
/// cleanup rules (see [`manualhive_core::clean_text`]), once per rules
/// version. Works in batches of [`CLEAN_BATCH`] pages, one transaction
/// each, so a large library does not hold the write lock for long; the
/// rules version is recorded only after the last batch (an interrupted run
/// starts over, which is harmless). Changed pages are queued for the search
/// index by the `pages` triggers; the figures found on them stay (only the
/// words' text changes, not their boxes; see migration 0022). Returns the
/// number of pages changed.
pub fn clean_stored(conn: &mut Connection) -> Result<usize> {
    let done: Option<i64> = crate::settings::get(conn, TEXT_CLEAN_KEY)?;
    if done.is_some_and(|v| v >= manualhive_core::TEXT_CLEAN_VERSION) {
        return Ok(0);
    }
    let mut changed = 0;
    let mut last_id = 0_i64;
    loop {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Only the words' text changes, never their boxes: the figures
        // found on the page stay (trigger `ai_figures_page_changed`).
        tx.execute("INSERT OR IGNORE INTO pages_cleaning (id) VALUES (1)", [])?;
        let mut seen = 0;
        {
            let mut read =
                tx.prepare("SELECT id, text, words FROM pages WHERE id > ?1 ORDER BY id LIMIT ?2")?;
            let mut write = tx.prepare(&format!(
                "UPDATE pages SET text = ?2, words = ?3, updated_at = {NOW_MS} WHERE id = ?1"
            ))?;
            let rows = read.query_map(params![last_id, CLEAN_BATCH], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (id, text, words_json) = row?;
                seen += 1;
                last_id = id;
                let clean = manualhive_core::clean_text(&text);
                let mut words_changed = false;
                // Unreadable word boxes are left as they are.
                let mut words: Vec<WordBox> = serde_json::from_str(&words_json).unwrap_or_default();
                for w in &mut words {
                    if let std::borrow::Cow::Owned(c) = manualhive_core::clean_text(&w.text) {
                        w.text = c;
                        words_changed = true;
                    }
                }
                if matches!(clean, std::borrow::Cow::Owned(_)) || words_changed {
                    let words = if words_changed {
                        serde_json::to_string(&words)?
                    } else {
                        words_json
                    };
                    write.execute(params![id, clean.as_ref(), words])?;
                    changed += 1;
                }
            }
        }
        tx.execute("DELETE FROM pages_cleaning", [])?;
        if seen < CLEAN_BATCH {
            crate::settings::set(&tx, TEXT_CLEAN_KEY, &manualhive_core::TEXT_CLEAN_VERSION)?;
            tx.commit()?;
            break;
        }
        tx.commit()?;
    }
    if changed > 0 {
        tracing::info!(
            pages = changed,
            version = manualhive_core::TEXT_CLEAN_VERSION,
            "cleaned stored page text"
        );
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{self, NewDocument, Provenance};

    #[test]
    fn language_runs() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        assert!(language_map(&conn, d).unwrap().is_empty());
        for (no, lang) in [
            (1, Some("de")),
            (2, Some("de")),
            (3, Some("en")),
            (4, None),
            (6, Some("en")),
        ] {
            let mut p = page(no, "Text");
            p.lang = lang.map(str::to_owned);
            upsert(&conn, d, &p).unwrap();
        }
        let runs = language_map(&conn, d).unwrap();
        let runs: Vec<(Option<&str>, i64, i64)> = runs
            .iter()
            .map(|r| (r.lang.as_deref(), r.from, r.to))
            .collect();
        assert_eq!(
            runs,
            [
                (Some("de"), 1, 2),
                (Some("en"), 3, 3),
                (None, 4, 4),
                (Some("en"), 6, 6)
            ]
        );
    }
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::DocType;

    fn doc(conn: &Connection) -> i64 {
        documents::insert_or_get(
            conn,
            &NewDocument {
                space_id: HOME,
                sha256: "1".repeat(64),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: "a.pdf".into(),
                title: None,
                doc_type: DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap()
        .0
        .id
    }

    fn page(no: i64, text: &str) -> PageInput {
        PageInput {
            page_no: no,
            text: text.into(),
            words: vec![WordBox {
                text: text.split(' ').next().unwrap().into(),
                x: 0.1,
                y: 0.2,
                w: 0.05,
                h: 0.01,
            }],
            lang: Some("en".into()),
            has_text_layer: true,
            ..Default::default()
        }
    }

    #[test]
    fn pages_codes_and_reprocessing() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        let p1 = upsert(&conn, d, &page(1, "Error E24 drain blocked")).unwrap();
        let p2 = upsert(&conn, d, &page(2, "Descaling")).unwrap();
        set_codes(
            &conn,
            p1,
            &[Code {
                raw: "E24".into(),
                normalized: "E24".into(),
            }],
        )
        .unwrap();
        assert_eq!(find_code(&conn, "E24").unwrap(), vec![(d, 1)]);
        let got = get(&conn, d, 1).unwrap();
        assert_eq!(got.words[0].text, "Error");
        assert_eq!(list(&conn, d).unwrap().len(), 2);

        // Re-processing keeps the row id and clears codes.
        let mut again = page(1, "Fehler E24");
        again.ocr = true;
        again.lang = Some("de".into());
        assert_eq!(upsert(&conn, d, &again).unwrap(), p1);
        assert!(codes(&conn, p1).unwrap().is_empty());
        assert!(get(&conn, d, 1).unwrap().ocr);
        set_lang(&conn, p2, Some("fr")).unwrap();
        assert_eq!(get(&conn, d, 2).unwrap().lang.as_deref(), Some("fr"));

        assert_eq!(truncate(&conn, d, 1).unwrap(), 1);
        assert_eq!(count(&conn, d).unwrap(), 1);
        assert!(upsert(&conn, d, &page(0, "x")).is_err());
    }

    #[test]
    fn toc_nesting() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        let input = |level, title: &str, page| TocInput {
            level,
            title: title.into(),
            page_no: Some(page),
        };
        set_toc(
            &conn,
            d,
            &[
                input(0, "Safety", 2),
                input(1, "Children", 3),
                input(1, "Electrical", 4),
                input(2, "Fuses", 4),
                input(0, "Error codes", 40),
            ],
        )
        .unwrap();
        let t = toc(&conn, d).unwrap();
        assert_eq!(t.len(), 5);
        assert_eq!(t[0].parent_id, None);
        assert_eq!(t[1].parent_id, Some(t[0].id));
        assert_eq!(t[2].parent_id, Some(t[0].id));
        assert_eq!(t[3].parent_id, Some(t[2].id));
        assert_eq!(t[4].parent_id, None);
        // Replacing works.
        set_toc(&conn, d, &[input(0, "Only", 1)]).unwrap();
        assert_eq!(toc(&conn, d).unwrap().len(), 1);
    }

    #[test]
    fn index_walk() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        let p1 = upsert(&conn, d, &page(1, "E24")).unwrap();
        upsert(&conn, d, &page(2, "Inbox page")).unwrap();
        set_codes(
            &conn,
            p1,
            &[Code {
                raw: "E-24".into(),
                normalized: "E24".into(),
            }],
        )
        .unwrap();
        let dev = crate::devices::create(
            &conn,
            HOME,
            &crate::devices::DeviceInput {
                name: "Washer".into(),
                ..Default::default()
            },
        )
        .unwrap();
        documents::link(&conn, dev.id, d).unwrap();
        let mut seen = Vec::new();
        for_each_index_page(&conn, None, |p| {
            seen.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].device_ids, vec![dev.id]);
        assert_eq!(seen[0].codes, vec!["E24".to_string()]);
        assert_eq!(seen[0].space_id, HOME);
        assert!(seen[1].codes.is_empty());
        let mut n = 0;
        for_each_index_page(&conn, Some(d + 1), |_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 0);
    }
}
