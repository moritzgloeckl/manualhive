//! AI suggestions for import and structured extraction (migration
//! 0024). Nothing here is ever reader-visible or applied by itself:
//!
//! - **Smart import** ([`ImportSuggestion`]): what the AI read on an Inbox
//!   document or a nameplate photo (brand, model, serial, device type,
//!   document type), shown next to the rule-based suggestions with an "AI"
//!   label until a user takes a value.
//! - **Structured extraction** ([`Extraction`]): error codes, maintenance
//!   intervals and parts found on a page, each with its verbatim quote.
//!   Editors accept (a confirmed card, a task, a consumable) or dismiss
//!   them; readers never see an open suggestion.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai_text::{ELIGIBLE, Provenance};
use crate::{DbError, NOW_MS, Result, found};

/// What a smart-import suggestion was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Document(i64),
    Nameplate(i64),
}

impl Target {
    fn column(self) -> (&'static str, i64) {
        match self {
            Target::Document(id) => ("document_id", id),
            Target::Nameplate(id) => ("nameplate_id", id),
        }
    }
}

/// What the AI read (each field may be missing). `flags`: field → why it
/// is not offered as a fill (`not_in_text`: a model or serial number
/// that is not in the OCR or text it was read from).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSuggestion {
    pub brand: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub device_type: Option<String>,
    pub doc_type: Option<String>,
    pub flags: BTreeMap<String, String>,
    /// The model that read it (`<provider id>/<model>`).
    pub model_id: String,
    pub prompt_version: i64,
    pub generated_at: i64,
    #[serde(skip)]
    pub source_hash: String,
}

/// Stores (replaces) the suggestion of `target`. Returns `false`, storing
/// nothing, when the target is a document AI may not read (any more,
/// [`crate::ai_text::AI_READABLE`]): it was retyped or turned into a link
/// while the model was answering.
pub fn store_import(conn: &Connection, target: Target, s: &ImportSuggestion) -> Result<bool> {
    let (col, id) = target.column();
    conn.execute(
        &format!("DELETE FROM ai_import_suggestions WHERE {col} = ?1"),
        [id],
    )?;
    if let Target::Document(doc) = target
        && !crate::ai_text::readable(conn, doc)?
    {
        return Ok(false);
    }
    let clip = |v: &Option<String>, max: usize| -> Option<String> {
        v.as_deref()
            .map(|t| t.trim().chars().take(max).collect::<String>())
            .filter(|t| !t.is_empty())
    };
    conn.execute(
        &format!(
            "INSERT INTO ai_import_suggestions
                 ({col}, brand, model, serial, device_type, doc_type, flags, source_hash,
                  model_id, prompt_version, generated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
        ),
        params![
            id,
            clip(&s.brand, 200),
            clip(&s.model, 200),
            clip(&s.serial, 200),
            clip(&s.device_type, 200),
            clip(&s.doc_type, 40),
            serde_json::to_string(&s.flags)?,
            s.source_hash,
            s.model_id,
            s.prompt_version,
            s.generated_at
        ],
    )?;
    Ok(true)
}

fn import_row(r: &Row<'_>) -> rusqlite::Result<ImportSuggestion> {
    let flags: String = r.get(5)?;
    Ok(ImportSuggestion {
        brand: r.get(0)?,
        model: r.get(1)?,
        serial: r.get(2)?,
        device_type: r.get(3)?,
        doc_type: r.get(4)?,
        flags: serde_json::from_str(&flags).unwrap_or_default(),
        source_hash: r.get(6)?,
        model_id: r.get(7)?,
        prompt_version: r.get(8)?,
        generated_at: r.get(9)?,
    })
}

const IMPORT_COLS: &str = "brand, model, serial, device_type, doc_type, flags, source_hash, \
                           model_id, prompt_version, generated_at";

/// The suggestion of `target`, if the AI read it.
pub fn import_for(conn: &Connection, target: Target) -> Result<Option<ImportSuggestion>> {
    let (col, id) = target.column();
    Ok(conn
        .query_row(
            &format!("SELECT {IMPORT_COLS} FROM ai_import_suggestions WHERE {col} = ?1"),
            [id],
            import_row,
        )
        .optional()?)
}

/// What an Inbox document's AI reading is made from: the file and its
/// pages (`<sha256>:<largest page id>`), so reprocessing reads it again.
pub fn document_source(conn: &Connection, document_id: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT d.sha256 || ':' || ifnull((SELECT max(id) FROM pages WHERE document_id = d.id), 0)
           FROM documents d WHERE d.id = ?1",
        [document_id],
        |r| r.get(0),
    )?)
}

/// FNV-1a, 64 bit, as hex.
pub fn short_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// What a nameplate's AI reading is made from: the photo and its OCR text.
pub fn nameplate_source(sha256: &str, ocr_text: &str) -> String {
    format!("{sha256}:{}", short_hash(ocr_text))
}

/// Inbox documents (finished files linked to no device, with text; never
/// receipts or warranty papers) whose
/// AI reading is missing or older than their pages, newest first, at
/// most `limit`.
pub fn inbox_waiting(conn: &Connection, limit: usize) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(&format!(
        "WITH docs AS (
             SELECT d.id, d.sha256 || ':' ||
                    ifnull((SELECT max(id) FROM pages WHERE document_id = d.id), 0) AS src
               FROM documents d
              WHERE {ELIGIBLE}
                AND NOT EXISTS (SELECT 1 FROM device_documents dd WHERE dd.document_id = d.id)
                AND EXISTS (SELECT 1 FROM pages p WHERE p.document_id = d.id
                               AND length(trim(p.text)) > 0)
         )
         SELECT id, src FROM docs
          WHERE NOT EXISTS (SELECT 1 FROM ai_import_suggestions s
                             WHERE s.document_id = docs.id AND s.source_hash = docs.src)
          ORDER BY id DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Nameplate drafts whose OCR is done and whose AI reading is missing or
/// older than their OCR text, newest first, at most `limit`: `(id,
/// source)`.
pub fn nameplates_waiting(conn: &Connection, limit: usize) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT n.id, n.sha256, n.ocr_text, s.source_hash
           FROM nameplate_drafts n
           LEFT JOIN ai_import_suggestions s ON s.nameplate_id = n.id
          WHERE n.status IN ('ready', 'failed')
          ORDER BY n.id DESC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let (id, sha, ocr, have): (i64, String, String, Option<String>) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let src = nameplate_source(&sha, &ocr);
        if have.as_deref() != Some(src.as_str()) {
            out.push((id, src));
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ extraction --

/// What an extracted item becomes once accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractKind {
    /// An error-code card.
    Code,
    /// A maintenance task.
    Task,
    /// A part or consumable.
    Part,
}

impl ExtractKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ExtractKind::Code => "code",
            ExtractKind::Task => "task",
            ExtractKind::Part => "part",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "task" => ExtractKind::Task,
            "part" => ExtractKind::Part,
            _ => ExtractKind::Code,
        }
    }
}

/// Where a suggestion stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractStatus {
    Suggested,
    Accepted,
    Dismissed,
}

impl ExtractStatus {
    fn parse(s: &str) -> Self {
        match s {
            "accepted" => ExtractStatus::Accepted,
            "dismissed" => ExtractStatus::Dismissed,
            _ => ExtractStatus::Suggested,
        }
    }
}

/// A checked item the AI found on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct NewExtraction {
    pub kind: ExtractKind,
    /// Identity on the page (`code:E24`, `task:<folded title>`,
    /// `part:<part number>`).
    pub key: String,
    pub fields: Value,
    /// The page's own words the item rests on.
    pub quote: String,
}

/// A stored suggestion.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Extraction {
    pub id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub kind: ExtractKind,
    pub key: String,
    pub fields: Value,
    pub quote: String,
    pub status: ExtractStatus,
    pub result_id: Option<i64>,
    /// The model that found it (`<provider id>/<model>`).
    pub model_id: String,
    pub prompt_version: i64,
    pub generated_at: i64,
}

const EXTRACT_COLS: &str = "id, document_id, page_no, kind, key, fields, quote, status, \
                            result_id, model_id, prompt_version, generated_at";

fn extraction_row(r: &Row<'_>) -> rusqlite::Result<Extraction> {
    let kind: String = r.get(3)?;
    let fields: String = r.get(5)?;
    let status: String = r.get(7)?;
    Ok(Extraction {
        id: r.get(0)?,
        document_id: r.get(1)?,
        page_no: r.get(2)?,
        kind: ExtractKind::parse(&kind),
        key: r.get(4)?,
        fields: serde_json::from_str(&fields).unwrap_or(Value::Null),
        quote: r.get(6)?,
        status: ExtractStatus::parse(&status),
        result_id: r.get(8)?,
        model_id: r.get(9)?,
        prompt_version: r.get(10)?,
        generated_at: r.get(11)?,
    })
}

/// Most suggestions kept per page (hostile input).
pub const MAX_PER_PAGE: usize = 100;

/// Replaces the open suggestions of one page with `items` (items whose
/// key a decided suggestion of the page has are not offered again).
/// Returns how many were stored, or `None` (nothing stored) when AI may
/// not read the document (any more, [`crate::ai_text::AI_READABLE`]).
pub fn store_page(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
    items: &[NewExtraction],
    prov: &Provenance,
) -> Result<Option<usize>> {
    if !crate::ai_text::readable(conn, document_id)? {
        return Ok(None);
    }
    conn.execute(
        "DELETE FROM ai_extractions WHERE document_id = ?1 AND page_no = ?2
            AND status = 'suggested'",
        (document_id, page_no),
    )?;
    let mut stmt = conn.prepare(
        "INSERT INTO ai_extractions
             (document_id, page_no, kind, key, fields, quote, model_id, prompt_version,
              generated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT DO NOTHING",
    )?;
    let mut n = 0;
    for it in items.iter().take(MAX_PER_PAGE) {
        let key: String = it.key.chars().take(300).collect();
        let quote: String = it.quote.chars().take(1000).collect();
        if key.is_empty() || quote.trim().is_empty() {
            continue;
        }
        n += stmt.execute(params![
            document_id,
            page_no,
            it.kind.as_str(),
            key,
            serde_json::to_string(&it.fields)?,
            quote,
            prov.model,
            prov.prompt_version,
            prov.generated_at
        ])?;
    }
    Ok(Some(n))
}

pub fn get_extraction(conn: &Connection, id: i64) -> Result<Extraction> {
    found(
        conn.query_row(
            &format!("SELECT {EXTRACT_COLS} FROM ai_extractions WHERE id = ?1"),
            [id],
            extraction_row,
        ),
        "suggestion",
    )
}

/// The suggestions of a document (open ones only unless `all`), by page.
pub fn for_document(conn: &Connection, document_id: i64, all: bool) -> Result<Vec<Extraction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {EXTRACT_COLS} FROM ai_extractions
          WHERE document_id = ?1 AND (?2 OR status = 'suggested')
          ORDER BY page_no, id"
    ))?;
    let rows = stmt.query_map(params![document_id, all], extraction_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The open suggestions of the documents linked to a device, in document
/// order, then by page.
pub fn open_for_device(conn: &Connection, device_id: i64) -> Result<Vec<Extraction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM ai_extractions x
           JOIN device_documents dd ON dd.document_id = x.document_id
          WHERE dd.device_id = ?1 AND x.status = 'suggested'
          ORDER BY dd.sort, dd.created_at, x.document_id, x.page_no, x.id",
        EXTRACT_COLS
            .split(", ")
            .map(|c| format!("x.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))?;
    let rows = stmt.query_map([device_id], extraction_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Records an editor's decision on an open suggestion. `generated_at`
/// must be the one the editor saw (`Conflict` when it changed or was
/// decided already).
pub fn decide(
    conn: &Connection,
    id: i64,
    generated_at: i64,
    accepted: bool,
    result_id: Option<i64>,
    by: Option<i64>,
) -> Result<()> {
    let x = get_extraction(conn, id)?;
    if x.status != ExtractStatus::Suggested {
        return Err(DbError::Conflict(
            "this suggestion was already decided".into(),
        ));
    }
    if x.generated_at != generated_at {
        return Err(DbError::Conflict(
            "this suggestion changed since you saw it; look at it again".into(),
        ));
    }
    conn.execute(
        &format!(
            "UPDATE ai_extractions SET status = ?2, result_id = ?3, decided_by = ?4,
                 decided_at = {NOW_MS}
             WHERE id = ?1 AND status = 'suggested'"
        ),
        params![
            id,
            if accepted { "accepted" } else { "dismissed" },
            result_id,
            by
        ],
    )?;
    Ok(())
}

/// A document waiting for structured extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractDocument {
    pub document_id: i64,
    /// Its largest page id (new pages make new work).
    pub max_page_id: i64,
    /// A favorite device's document or one with pinned pages.
    pub preferred: bool,
}

/// The documents structured extraction looks at: finished files that are
/// not receipts or warranty papers, with pages.
pub fn extract_documents(conn: &Connection) -> Result<Vec<ExtractDocument>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT x.id, x.m, x.preferred FROM (
             SELECT d.id, (SELECT max(id) FROM pages WHERE document_id = d.id) AS m,
                    EXISTS (SELECT 1 FROM favorites f WHERE f.document_id = d.id)
                    OR EXISTS (SELECT 1 FROM favorites f JOIN device_documents dd
                                 ON dd.device_id = f.device_id WHERE dd.document_id = d.id)
                    OR EXISTS (SELECT 1 FROM pinned_pages pp WHERE pp.document_id = d.id)
                    AS preferred
               FROM documents d
              WHERE {ELIGIBLE}
         ) x WHERE x.m IS NOT NULL
         ORDER BY x.id"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(ExtractDocument {
            document_id: r.get(0)?,
            max_page_id: r.get(1)?,
            preferred: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether a job of `kind` with `key` was ever queued.
pub fn job_known(conn: &Connection, kind: &str, key: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM ai_jobs WHERE kind = ?1 AND dedupe_key = ?2
                AND state IN ('queued', 'running', 'done', 'failed')",
            (kind, key),
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(conn: &Connection) -> i64 {
        crate::documents::insert_or_get(
            conn,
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
        .id
    }

    fn prov(at: i64) -> Provenance {
        Provenance {
            model: "1/m".into(),
            prompt_version: 1,
            generated_at: at,
        }
    }

    fn item(code: &str) -> NewExtraction {
        NewExtraction {
            kind: ExtractKind::Code,
            key: format!("code:{code}"),
            fields: json!({"code": code, "meaning": "", "remedy": ""}),
            quote: format!("{code} fault"),
        }
    }

    #[test]
    fn a_new_run_replaces_open_suggestions_and_keeps_decided_ones() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        assert_eq!(
            store_page(&conn, d, 1, &[item("E1"), item("E2")], &prov(10)).unwrap(),
            Some(2)
        );
        let all = for_document(&conn, d, false).unwrap();
        let e1 = all.iter().find(|x| x.key == "code:E1").unwrap();
        assert!(matches!(
            decide(&conn, e1.id, 9, true, Some(5), None),
            Err(DbError::Conflict(_))
        ));
        decide(&conn, e1.id, 10, true, Some(5), None).unwrap();
        assert!(matches!(
            decide(&conn, e1.id, 10, false, None, None),
            Err(DbError::Conflict(_))
        ));
        // Again: E1 (decided) is not offered again, E2 is replaced, E3 new.
        assert_eq!(
            store_page(
                &conn,
                d,
                1,
                &[item("E1"), item("E2"), item("E3")],
                &prov(20)
            )
            .unwrap(),
            Some(2)
        );
        let open: Vec<String> = for_document(&conn, d, false)
            .unwrap()
            .into_iter()
            .map(|x| x.key)
            .collect();
        assert_eq!(open, ["code:E2", "code:E3"]);
        let e1 = get_extraction(&conn, e1.id).unwrap();
        assert_eq!(e1.status, ExtractStatus::Accepted);
        assert_eq!(e1.result_id, Some(5));
        assert_eq!(e1.generated_at, 10);
    }

    #[test]
    fn import_suggestions_are_replaced_per_target() {
        let conn = crate::open_in_memory().unwrap();
        let d = doc(&conn);
        let mut s = ImportSuggestion {
            brand: Some(" Bosch ".into()),
            model: Some("SMS4".into()),
            source_hash: "a".into(),
            model_id: "1/m".into(),
            prompt_version: 1,
            generated_at: 5,
            ..Default::default()
        };
        s.flags.insert("model".into(), "not_in_text".into());
        store_import(&conn, Target::Document(d), &s).unwrap();
        s.brand = Some("Miele".into());
        store_import(&conn, Target::Document(d), &s).unwrap();
        let got = import_for(&conn, Target::Document(d)).unwrap().unwrap();
        assert_eq!(got.brand.as_deref(), Some("Miele"));
        assert_eq!(got.flags["model"], "not_in_text");
        assert!(import_for(&conn, Target::Nameplate(1)).unwrap().is_none());
        conn.execute("DELETE FROM documents WHERE id = ?1", [d])
            .unwrap();
        assert!(import_for(&conn, Target::Document(d)).unwrap().is_none());
    }
}
