//! Chunks and vectors for hybrid search (tables `ai_chunks` and
//! `ai_vectors`).
//!
//! - Only documents AI may read are chunked and embedded
//!   ([`crate::ai_text::ELIGIBLE`]: finished files, never receipts,
//!   warranty papers or links); every read below (planning, the chunks a
//!   job sends, the chunks a search resolves) applies the same rule, and
//!   migration 0028 deletes the chunks (and so the vectors) of a document
//!   retyped to a receipt or warranty paper.
//! - Pages of finished (`ready`) documents are cut into chunks
//!   ([`chunk_text`]: the whole page, or overlapping windows of a long
//!   page) by [`chunk_pending_pages`]. A page whose text changes loses its
//!   chunks (trigger `ai_chunks_page_text`) and is chunked again.
//! - Each chunk gets one vector of the current embedding model
//!   ([`store_vectors`]): unit length, int8-quantized, with the model id,
//!   dimension and scale. A vector of another model counts as missing
//!   ([`missing_by_document`], [`missing_chunks`]) until it is replaced.
//! - [`scan`] streams the vectors of one model row by row (never all at
//!   once) to the caller, which keeps only its best few.

use rusqlite::{Connection, OptionalExtension, ToSql, params};

use crate::ai_text::{AI_READABLE, ELIGIBLE};
use crate::{Result, now_ms};

/// Longest chunk (characters). Most embedding models read 512 tokens or
/// more; 1200 characters stay well below that in every household
/// language.
pub const CHUNK_CHARS: usize = 1200;
/// Characters a window shares with the one before it on long pages.
pub const CHUNK_OVERLAP: usize = 200;

/// Cuts a page's text into chunks: the whole page when it fits, otherwise
/// windows of at most [`CHUNK_CHARS`] characters that overlap by about
/// [`CHUNK_OVERLAP`], cut at a space where one is near. Whitespace runs are
/// collapsed. Empty text gives no chunks.
pub fn chunk_text(text: &str) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let clean = words.join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= CHUNK_CHARS {
        return vec![clean];
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    loop {
        let mut end = (start + CHUNK_CHARS).min(chars.len());
        if end < chars.len() {
            // Cut at the last space in the window's last quarter.
            let floor = start + CHUNK_CHARS * 3 / 4;
            if let Some(sp) = (floor..end).rev().find(|&i| chars[i] == ' ') {
                end = sp;
            }
        }
        let piece: String = chars[start..end].iter().collect();
        let piece = piece.trim().to_owned();
        if !piece.is_empty() {
            out.push(piece);
        }
        if end >= chars.len() {
            break;
        }
        // The next window starts about CHUNK_OVERLAP before this end, at a
        // word start.
        let mut next = end.saturating_sub(CHUNK_OVERLAP).max(start + 1);
        while next < end && chars[next - 1] != ' ' {
            next += 1;
        }
        if next >= end {
            next = end;
        }
        start = next;
    }
    out
}

/// Chunks up to `limit` pages of documents AI may read ([`ELIGIBLE`])
/// that have text but no chunks yet. Returns how many pages were chunked.
pub fn chunk_pending_pages(conn: &mut Connection, limit: usize) -> Result<usize> {
    let tx = conn.transaction()?;
    let pages: Vec<(i64, i64, i64, String)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT p.id, p.document_id, p.page_no, p.text
             FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE} AND trim(p.text) <> ''
               AND NOT EXISTS (SELECT 1 FROM ai_chunks c WHERE c.page_id = p.id AND c.kind = 'page')
             ORDER BY p.id LIMIT ?1"
        ))?;
        let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    {
        let mut ins = tx.prepare(
            "INSERT INTO ai_chunks (page_id, document_id, page_no, seq, kind, text)
             VALUES (?1, ?2, ?3, ?4, 'page', ?5)",
        )?;
        for (page_id, doc, page_no, text) in &pages {
            for (seq, chunk) in chunk_text(text).iter().enumerate() {
                ins.execute(params![page_id, doc, page_no, seq as i64, chunk])?;
            }
        }
    }
    tx.commit()?;
    Ok(pages.len())
}

/// Chunks the visible AI text and the figure text readers may see
/// (approved or edited, else printed labels only; never the
/// editors' [`crate::ai_text::AiIndexText::review`] text) of up to `limit`
/// pages of documents AI may read ([`ELIGIBLE`]) that have none yet: one
/// `ai` chunk per page (its summaries, keywords and questions in every
/// language). Hidden AI text gets no
/// chunk; edits and hiding drop the old one (triggers of migration 0021).
/// Returns how many pages were chunked.
pub fn chunk_pending_ai_text(conn: &mut Connection, limit: usize) -> Result<usize> {
    let tx = conn.transaction()?;
    let pages: Vec<(i64, i64, i64, String)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT p.id, p.document_id, p.page_no, {}, {}
             FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE}
               AND (EXISTS (SELECT 1 FROM ai_page_texts t WHERE t.page_id = p.id
                              AND t.status <> 'hidden')
                    OR EXISTS (SELECT 1 FROM ai_figures f WHERE f.page_id = p.id
                              AND {} AND ({} OR f.printed <> '[]')))
               AND NOT EXISTS (SELECT 1 FROM ai_chunks c WHERE c.page_id = p.id AND c.kind = 'ai')
             ORDER BY p.id LIMIT ?1",
            crate::ai_text::INDEX_PAGE_ROWS_SQL,
            crate::ai_figures::INDEX_FIGURE_ROWS_SQL,
            crate::ai_figures::READER_VISIBLE_SQL,
            crate::ai_figures::READER_TEXT_SQL
        ))?;
        let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, doc, page_no, json, figures) = row?;
            let texts = crate::ai_text::index_texts(&json, "[]", &figures)?;
            out.push((id, doc, page_no, crate::ai_text::passage(&texts)));
        }
        out
    };
    {
        let mut ins = tx.prepare(
            "INSERT INTO ai_chunks (page_id, document_id, page_no, seq, kind, text)
             VALUES (?1, ?2, ?3, ?4, 'ai', ?5)",
        )?;
        for (page_id, doc, page_no, text) in &pages {
            for (seq, chunk) in chunk_text(text).iter().enumerate() {
                ins.execute(params![page_id, doc, page_no, seq as i64, chunk])?;
            }
        }
    }
    tx.commit()?;
    Ok(pages.len())
}

/// A document with chunks that have no vector of the current model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDoc {
    pub document_id: i64,
    /// Highest chunk id of the document (new chunks always raise it).
    pub max_chunk_id: i64,
    pub missing: i64,
    /// The document belongs to a favorite or has pinned pages.
    pub preferred: bool,
}

/// The documents AI may read ([`AI_READABLE`]) whose chunks lack a vector of
/// `model`.
pub fn missing_by_document(conn: &Connection, model: &str) -> Result<Vec<MissingDoc>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT c.document_id,
                (SELECT max(id) FROM ai_chunks x WHERE x.document_id = c.document_id),
                count(*),
                EXISTS (SELECT 1 FROM favorites f WHERE f.document_id = c.document_id)
                OR EXISTS (SELECT 1 FROM favorites f JOIN device_documents dd
                             ON dd.device_id = f.device_id
                           WHERE dd.document_id = c.document_id)
                OR EXISTS (SELECT 1 FROM pinned_pages pp WHERE pp.document_id = c.document_id)
         FROM ai_chunks c JOIN documents d ON d.id = c.document_id
         LEFT JOIN ai_vectors v ON v.chunk_id = c.id AND v.model = ?1
         WHERE v.chunk_id IS NULL AND {AI_READABLE}
         GROUP BY c.document_id ORDER BY c.document_id"
    ))?;
    let rows = stmt.query_map([model], |r| {
        Ok(MissingDoc {
            document_id: r.get(0)?,
            max_chunk_id: r.get(1)?,
            missing: r.get(2)?,
            preferred: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Up to `limit` chunks of `document_id` without a vector of `model`
/// (id and text, in id order); none when AI may not read the document
/// ([`AI_READABLE`]).
pub fn missing_chunks(
    conn: &Connection,
    document_id: i64,
    model: &str,
    limit: usize,
) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT c.id, c.text FROM ai_chunks c JOIN documents d ON d.id = c.document_id
         LEFT JOIN ai_vectors v ON v.chunk_id = c.id AND v.model = ?2
         WHERE c.document_id = ?1 AND v.chunk_id IS NULL AND {AI_READABLE}
         ORDER BY c.id LIMIT ?3"
    ))?;
    let rows = stmt.query_map(
        params![document_id, model, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One quantized vector to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewVector {
    pub chunk_id: i64,
    pub scale: f32,
    /// The int8 components as bytes (two's complement).
    pub bytes: Vec<u8>,
}

/// Stores vectors of `model` (replacing any earlier vector of the chunks).
/// Chunks deleted meanwhile are skipped. Returns how many were stored.
pub fn store_vectors(conn: &mut Connection, model: &str, vectors: &[NewVector]) -> Result<usize> {
    let tx = conn.transaction()?;
    let mut n = 0;
    {
        let mut ins = tx.prepare(
            "INSERT OR REPLACE INTO ai_vectors (chunk_id, model, dims, scale, vec, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE EXISTS (SELECT 1 FROM ai_chunks WHERE id = ?1)",
        )?;
        let now = now_ms();
        for v in vectors {
            n += ins.execute(params![
                v.chunk_id,
                model,
                v.bytes.len() as i64,
                f64::from(v.scale),
                v.bytes,
                now
            ])?;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// How far the embedding of `model` has come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Coverage {
    pub chunks: i64,
    /// Chunks with a vector of the current model.
    pub embedded: i64,
    /// Pages of documents AI may read with text that are not chunked yet.
    pub pages_waiting: i64,
}

pub fn coverage(conn: &Connection, model: Option<&str>) -> Result<Coverage> {
    let chunks: i64 = conn.query_row("SELECT count(*) FROM ai_chunks", [], |r| r.get(0))?;
    let embedded: i64 = match model {
        Some(m) => conn.query_row(
            "SELECT count(*) FROM ai_vectors WHERE model = ?1",
            [m],
            |r| r.get(0),
        )?,
        None => 0,
    };
    let pages_waiting: i64 = conn.query_row(
        &format!(
            "SELECT count(*) FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE} AND trim(p.text) <> ''
               AND NOT EXISTS (SELECT 1 FROM ai_chunks c WHERE c.page_id = p.id AND c.kind = 'page')"
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(Coverage {
        chunks,
        embedded,
        pages_waiting,
    })
}

/// Whether any vector of `model` exists.
pub fn has_vectors(conn: &Connection, model: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM ai_vectors WHERE model = ?1 LIMIT 1",
            [model],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// What a vector scan is limited to (the same restrictions as the text
/// search).
#[derive(Debug, Clone, Default)]
pub struct ScanFilter {
    /// Only chunks of documents linked to this device.
    pub device: Option<i64>,
    /// Only chunks of documents linked to any of these devices (empty:
    /// none).
    pub devices: Option<Vec<i64>>,
    /// Only chunks of this document.
    pub document: Option<i64>,
    /// "My language only": skip pages whose language is known and not one
    /// of these.
    pub langs: Vec<String>,
    /// Documents left out.
    pub exclude_documents: Vec<i64>,
    /// Only chunks of documents in these spaces (empty: none),
    /// applied in the scan, before any vector is scored.
    pub spaces: Option<Vec<i64>>,
}

/// Streams every vector of `model` with `dims` components that passes
/// `filter` to `f` (chunk id, scale, int8 components as bytes), one row at
/// a time: memory stays flat however many vectors there are. Returns how
/// many rows were scanned.
pub fn scan(
    conn: &Connection,
    model: &str,
    dims: usize,
    filter: &ScanFilter,
    mut f: impl FnMut(i64, f32, &[u8]),
) -> Result<usize> {
    let mut sql = String::from("SELECT v.chunk_id, v.scale, v.vec FROM ai_vectors v");
    let mut args: Vec<Box<dyn ToSql>> = vec![Box::new(model.to_owned()), Box::new(dims as i64)];
    let filtered = filter.device.is_some()
        || filter.devices.is_some()
        || filter.document.is_some()
        || !filter.langs.is_empty()
        || !filter.exclude_documents.is_empty()
        || filter.spaces.is_some();
    if filtered {
        sql.push_str(" JOIN ai_chunks c ON c.id = v.chunk_id");
    }
    sql.push_str(" WHERE v.model = ?1 AND v.dims = ?2");
    if let Some(d) = filter.document {
        args.push(Box::new(d));
        sql.push_str(&format!(" AND c.document_id = ?{}", args.len()));
    }
    if let Some(d) = filter.device {
        args.push(Box::new(d));
        sql.push_str(&format!(
            " AND c.document_id IN (SELECT document_id FROM device_documents WHERE device_id = ?{})",
            args.len()
        ));
    }
    if let Some(devices) = &filter.devices {
        args.push(Box::new(serde_json::to_string(devices)?));
        sql.push_str(&format!(
            " AND c.document_id IN (SELECT document_id FROM device_documents
                  WHERE device_id IN (SELECT value FROM json_each(?{})))",
            args.len()
        ));
    }
    if let Some(spaces) = &filter.spaces {
        sql.push_str(&format!(
            " AND c.document_id IN (SELECT id FROM documents WHERE {})",
            crate::spaces::in_list("space_id", spaces)
        ));
    }
    if !filter.exclude_documents.is_empty() {
        args.push(Box::new(serde_json::to_string(&filter.exclude_documents)?));
        sql.push_str(&format!(
            " AND c.document_id NOT IN (SELECT value FROM json_each(?{}))",
            args.len()
        ));
    }
    if !filter.langs.is_empty() {
        args.push(Box::new(serde_json::to_string(&filter.langs)?));
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM pages p WHERE p.id = c.page_id
                  AND p.lang IS NOT NULL AND p.lang <> ''
                  AND lower(p.lang) NOT IN (SELECT value FROM json_each(?{})))",
            args.len()
        ));
    }
    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn ToSql> = args.iter().map(AsRef::as_ref).collect();
    let mut rows = stmt.query(refs.as_slice())?;
    let mut n = 0;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let scale: f64 = row.get(1)?;
        let bytes = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
        #[allow(clippy::cast_possible_truncation)]
        f(id, scale as f32, bytes);
        n += 1;
    }
    Ok(n)
}

/// A chunk found by a vector scan, with where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkRef {
    pub chunk_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub text: String,
    /// The chunk is AI text, not the page's own text.
    pub ai: bool,
}

/// The chunks with these ids (unknown ids, and chunks of documents AI may
/// not read, [`AI_READABLE`], are skipped).
pub fn chunks(conn: &Connection, ids: &[i64]) -> Result<Vec<ChunkRef>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT c.id, c.document_id, c.page_no, c.text, c.kind = 'ai'
         FROM ai_chunks c JOIN documents d ON d.id = c.document_id
         WHERE c.id IN (SELECT value FROM json_each(?1)) AND {AI_READABLE}"
    ))?;
    let rows = stmt.query_map([serde_json::to_string(ids)?], |r| {
        Ok(ChunkRef {
            chunk_id: r.get(0)?,
            document_id: r.get(1)?,
            page_no: r.get(2)?,
            text: r.get(3)?,
            ai: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_pages_are_one_chunk_and_long_ones_overlap() {
        assert!(chunk_text("  \n ").is_empty());
        assert_eq!(chunk_text("Pump  out\nthe water"), ["Pump out the water"]);

        let words: Vec<String> = (0..600).map(|i| format!("w{i:04}")).collect();
        let text = words.join(" ");
        let chunks = chunk_text(&text);
        assert!(chunks.len() >= 3, "{}", chunks.len());
        for c in &chunks {
            assert!(c.chars().count() <= CHUNK_CHARS);
            // Cut between words.
            assert!(
                c.starts_with('w') && c.split(' ').all(|w| w.len() == 5),
                "{c}"
            );
        }
        // Consecutive chunks overlap, and together they cover every word.
        for pair in chunks.windows(2) {
            let last = pair[0].split(' ').next_back().unwrap();
            assert!(pair[1].contains(last), "no overlap");
        }
        for w in &words {
            assert!(chunks.iter().any(|c| c.contains(w.as_str())), "{w} lost");
        }
    }
}
