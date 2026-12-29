//! Cheat sheets (migration 0025): what editors did to the lines of a
//! device's cheat sheet ([`Edit`]) and the key functions the AI wrote for
//! it ([`AiFunction`]). The sheet itself is built on demand from its
//! sources (`crates/server/src/cheat.rs`); nothing here is shown to
//! readers by itself.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row};
use serde::Serialize;

use crate::{DbError, Result, now_ms};

/// Longest edited line text (characters).
pub const MAX_TEXT_CHARS: usize = 500;
/// Most AI key functions kept per device.
pub const MAX_FUNCTIONS: usize = 12;

/// What editors did to one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Edit {
    pub line_key: String,
    /// The editor's own wording, if any.
    pub user_text: Option<String>,
    pub hidden: bool,
    /// The AI-written `base_text` was approved by an editor.
    pub approved: bool,
    /// The generated text when the edit or approval was made.
    pub base_text: String,
    pub edited_by: Option<i64>,
    pub edited_at: i64,
    /// The document an AI-derived `base_text` came from (migration 0030):
    /// when it may no longer be read by AI, `base_text` is cleared and the
    /// approval withdrawn.
    #[serde(skip)]
    pub source_document_id: Option<i64>,
}

fn edit_row(r: &Row<'_>) -> rusqlite::Result<Edit> {
    Ok(Edit {
        line_key: r.get(0)?,
        user_text: r.get(1)?,
        hidden: r.get(2)?,
        approved: r.get(3)?,
        base_text: r.get(4)?,
        edited_by: r.get(5)?,
        edited_at: r.get(6)?,
        source_document_id: r.get(7)?,
    })
}

const EDIT_COLS: &str =
    "line_key, user_text, hidden, approved, base_text, edited_by, edited_at, source_document_id";

/// The edits of a device's sheet by line key.
pub fn edits(conn: &Connection, device_id: i64) -> Result<HashMap<String, Edit>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {EDIT_COLS} FROM cheat_sheet_edits WHERE device_id = ?1"
    ))?;
    let rows = stmt.query_map([device_id], edit_row)?;
    let mut out = HashMap::new();
    for e in rows {
        let e = e?;
        out.insert(e.line_key.clone(), e);
    }
    Ok(out)
}

/// A change to one line. Absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditChange {
    /// `Some(Some(text))` sets the editor's wording, `Some(None)` removes it.
    pub user_text: Option<Option<String>>,
    pub hidden: Option<bool>,
    /// Approves (or withdraws the approval of) the current generated text.
    pub approved: Option<bool>,
}

/// Applies `change` to the line `key` of a device's sheet, whose generated
/// text is now `generated`: the stored `base_text` becomes `generated`
/// whenever the wording or the approval changes. A wording change keeps an
/// approval only when the approved base text is still the generated text
/// (an approval of `generated` itself must be explicit, checked by the
/// caller against what the editor saw). A line left with nothing
/// (no wording, not hidden, not approved) loses its row.
pub fn set_edit(
    conn: &Connection,
    device_id: i64,
    key: &str,
    generated: &str,
    change: &EditChange,
    by: Option<i64>,
) -> Result<Option<Edit>> {
    set_edit_from(conn, device_id, key, generated, None, change, by)
}

/// [`set_edit`] for a line whose generated text comes from the document
/// `source` (AI-derived lines: figure legends and key functions). The
/// document is stored whenever `base_text` becomes `generated`, so the
/// AI text kept there is cleared when the document may no longer be read
/// by AI (migration 0030).
pub fn set_edit_from(
    conn: &Connection,
    device_id: i64,
    key: &str,
    generated: &str,
    source: Option<i64>,
    change: &EditChange,
    by: Option<i64>,
) -> Result<Option<Edit>> {
    if key.is_empty() || key.chars().count() > 300 {
        return Err(DbError::Invalid("unknown cheat sheet line".into()));
    }
    let old: Option<Edit> = conn
        .query_row(
            &format!(
                "SELECT {EDIT_COLS} FROM cheat_sheet_edits WHERE device_id = ?1 AND line_key = ?2"
            ),
            (device_id, key),
            edit_row,
        )
        .optional()?;
    let mut user_text = old.as_ref().and_then(|o| o.user_text.clone());
    let mut hidden = old.as_ref().is_some_and(|o| o.hidden);
    let mut approved = old.as_ref().is_some_and(|o| o.approved);
    let mut base_text = old
        .as_ref()
        .map_or_else(|| generated.to_owned(), |o| o.base_text.clone());
    let mut source_document_id = old.as_ref().map_or(source, |o| o.source_document_id);
    if let Some(t) = &change.user_text {
        let t = t
            .as_deref()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty());
        if let Some(s) = &t
            && s.chars().count() > MAX_TEXT_CHARS
        {
            return Err(DbError::Invalid(format!(
                "the text is too long (at most {MAX_TEXT_CHARS} characters)"
            )));
        }
        user_text = t;
        // The approval was of the old base text: it carries over only when
        // that is still the generated text (else new, unseen AI text would
        // become approved). An explicit approval below sets it again.
        if old.as_ref().is_none_or(|o| o.base_text != generated) {
            approved = false;
        }
        base_text = generated.to_owned();
        source_document_id = source;
    }
    if let Some(h) = change.hidden {
        hidden = h;
    }
    if let Some(a) = change.approved {
        approved = a;
        base_text = generated.to_owned();
        source_document_id = source;
    }
    if user_text.is_none() && !hidden && !approved {
        conn.execute(
            "DELETE FROM cheat_sheet_edits WHERE device_id = ?1 AND line_key = ?2",
            (device_id, key),
        )?;
        return Ok(None);
    }
    let base_text: String = base_text.chars().take(4000).collect();
    conn.execute(
        "INSERT INTO cheat_sheet_edits
             (device_id, line_key, user_text, hidden, approved, base_text, edited_by, edited_at,
              source_document_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (device_id, line_key) DO UPDATE SET
             user_text = excluded.user_text, hidden = excluded.hidden,
             approved = excluded.approved, base_text = excluded.base_text,
             edited_by = excluded.edited_by, edited_at = excluded.edited_at,
             source_document_id = excluded.source_document_id",
        (
            device_id,
            key,
            &user_text,
            hidden,
            approved,
            &base_text,
            by,
            now_ms(),
            source_document_id,
        ),
    )?;
    Ok(Some(Edit {
        line_key: key.to_owned(),
        user_text,
        hidden,
        approved,
        base_text,
        edited_by: by,
        edited_at: now_ms(),
        source_document_id,
    }))
}

/// Clears the AI text kept by the edit `id` and withdraws its approval
/// (which was of that text); an edit left with nothing (no wording, not
/// hidden) goes. What the trigger of migration 0030 does when the edit's
/// source document may no longer be read by AI.
pub fn clear_ai_text(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM cheat_sheet_edits WHERE id = ?1 AND user_text IS NULL AND hidden = 0",
        [id],
    )?;
    conn.execute(
        "UPDATE cheat_sheet_edits SET base_text = '', approved = 0 WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// Removes what editors did to the line `key` (an edit whose line is gone
/// from the sheet, discarded by an editor). `false`: there was none.
pub fn discard_edit(conn: &Connection, device_id: i64, key: &str) -> Result<bool> {
    Ok(conn.execute(
        "DELETE FROM cheat_sheet_edits WHERE device_id = ?1 AND line_key = ?2",
        (device_id, key),
    )? > 0)
}

/// A key function the AI wrote for a device (never reader-visible by
/// itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiFunction {
    pub id: i64,
    pub device_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub name: String,
    pub description: String,
    pub quote: String,
    pub model_id: String,
    pub prompt_version: i64,
    pub generated_at: i64,
}

/// A checked key function to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFunction {
    pub document_id: i64,
    pub page_no: i64,
    pub name: String,
    pub description: String,
    pub quote: String,
}

/// The AI key functions of a device, in their order.
pub fn functions(conn: &Connection, device_id: i64) -> Result<Vec<AiFunction>> {
    let mut stmt = conn.prepare(
        "SELECT id, device_id, document_id, page_no, name, description, quote, model_id,
                prompt_version, generated_at
           FROM ai_cheat_functions WHERE device_id = ?1 ORDER BY ord, id",
    )?;
    let rows = stmt.query_map([device_id], |r| {
        Ok(AiFunction {
            id: r.get(0)?,
            device_id: r.get(1)?,
            document_id: r.get(2)?,
            page_no: r.get(3)?,
            name: r.get(4)?,
            description: r.get(5)?,
            quote: r.get(6)?,
            model_id: r.get(7)?,
            prompt_version: r.get(8)?,
            generated_at: r.get(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces the AI key functions of a device (at most
/// [`MAX_FUNCTIONS`]); returns how many were stored.
pub fn replace_functions(
    conn: &Connection,
    device_id: i64,
    items: &[NewFunction],
    model_id: &str,
    prompt_version: i64,
    generated_at: i64,
) -> Result<usize> {
    conn.execute(
        "DELETE FROM ai_cheat_functions WHERE device_id = ?1",
        [device_id],
    )?;
    let mut n = 0;
    // A function from a document AI may no longer read (retyped to a
    // receipt or warranty paper, or turned into a link, while the model
    // was answering) is left out.
    let sql = format!(
        "INSERT INTO ai_cheat_functions
             (device_id, document_id, page_no, ord, name, description, quote, model_id,
              prompt_version, generated_at)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
         WHERE EXISTS (SELECT 1 FROM documents d WHERE d.id = ?2 AND {})",
        crate::ai_text::AI_READABLE
    );
    for (ord, f) in items.iter().take(MAX_FUNCTIONS).enumerate() {
        n += conn.execute(
            &sql,
            rusqlite::params![
                device_id,
                f.document_id,
                f.page_no,
                ord as i64,
                f.name,
                f.description,
                f.quote,
                model_id,
                prompt_version,
                generated_at
            ],
        )?;
    }
    Ok(n)
}

/// The documents linked to a device with their page counts.
pub fn device_documents(conn: &Connection, device_id: i64) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT dd.document_id, (SELECT COUNT(*) FROM pages p WHERE p.document_id = dd.document_id)
           FROM device_documents dd WHERE dd.device_id = ?1 ORDER BY dd.document_id",
    )?;
    let rows = stmt.query_map([device_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The pages of `documents` as `(document_id, page_no, text)`, in the
/// order of `documents` and then page order (read once per sheet build).
pub fn pages(conn: &Connection, documents: &[i64]) -> Result<Vec<(i64, i64, String)>> {
    let mut stmt =
        conn.prepare("SELECT page_no, text FROM pages WHERE document_id = ?1 ORDER BY page_no")?;
    let mut out = Vec::new();
    for &d in documents {
        let rows = stmt.query_map([d], |r| {
            Ok((d, r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for p in rows {
            out.push(p?);
        }
    }
    Ok(out)
}

/// The codes found on the pages of `documents` as `(document_id, page_no,
/// normalized code)`, in the order of `documents` and then page order.
pub fn page_codes(conn: &Connection, documents: &[i64]) -> Result<Vec<(i64, i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT p.page_no, c.normalized FROM codes c JOIN pages p ON p.id = c.page_id
          WHERE p.document_id = ?1 ORDER BY p.page_no",
    )?;
    let mut out = Vec::new();
    for &d in documents {
        let rows = stmt.query_map([d], |r| {
            Ok((d, r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for p in rows {
            out.push(p?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{devices, open_in_memory};

    #[test]
    fn edits_are_kept_and_removed_when_empty() {
        let conn = open_in_memory().unwrap();
        let dev = devices::create(
            &conn,
            1,
            &devices::DeviceInput {
                name: "Washer".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let e = set_edit(
            &conn,
            dev,
            "code:1",
            "Pump blocked",
            &EditChange {
                user_text: Some(Some("  Pump   blocked: clean the filter ".into())),
                ..Default::default()
            },
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            e.user_text.as_deref(),
            Some("Pump blocked: clean the filter")
        );
        assert_eq!(e.base_text, "Pump blocked");
        let e = set_edit(
            &conn,
            dev,
            "code:1",
            "Pump blocked now",
            &EditChange {
                hidden: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap()
        .unwrap();
        assert!(e.hidden);
        assert_eq!(e.base_text, "Pump blocked", "hiding keeps the base text");
        assert_eq!(edits(&conn, dev).unwrap().len(), 1);
        set_edit(
            &conn,
            dev,
            "code:1",
            "x",
            &EditChange {
                user_text: Some(None),
                hidden: Some(false),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(edits(&conn, dev).unwrap().is_empty());
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        assert!(
            set_edit(
                &conn,
                dev,
                "code:1",
                "x",
                &EditChange {
                    user_text: Some(Some(long)),
                    ..Default::default()
                },
                None
            )
            .is_err()
        );
    }

    /// An approval of text A never carries over to new text B by an
    /// unrelated wording change.
    #[test]
    fn a_wording_change_does_not_approve_new_text() {
        let conn = open_in_memory().unwrap();
        let dev = devices::create(
            &conn,
            1,
            &devices::DeviceInput {
                name: "Washer".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let approve = EditChange {
            approved: Some(true),
            ..Default::default()
        };
        let e = set_edit(&conn, dev, "fn:eco", "A", &approve, None)
            .unwrap()
            .unwrap();
        assert!(e.approved);
        // The same text: a wording reset keeps the approval.
        let back = EditChange {
            user_text: Some(None),
            ..Default::default()
        };
        let e = set_edit(&conn, dev, "fn:eco", "A", &back, None)
            .unwrap()
            .unwrap();
        assert!(e.approved && e.base_text == "A");
        // New AI text B: saving without changes drops the approval (and
        // the line, which holds nothing else any more).
        assert_eq!(
            set_edit(&conn, dev, "fn:eco", "B", &back, None).unwrap(),
            None
        );
        // Own words on new text: kept, but not an approval of B.
        set_edit(&conn, dev, "fn:eco", "A", &approve, None).unwrap();
        let e = set_edit(
            &conn,
            dev,
            "fn:eco",
            "B",
            &EditChange {
                user_text: Some(Some("Mine".into())),
                ..Default::default()
            },
            None,
        )
        .unwrap()
        .unwrap();
        assert!(!e.approved);
        assert_eq!(e.base_text, "B");
        // An explicit approval of B with the wording change counts.
        let e = set_edit(
            &conn,
            dev,
            "fn:eco",
            "B",
            &EditChange {
                user_text: Some(None),
                approved: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap()
        .unwrap();
        assert!(e.approved && e.user_text.is_none());
    }

    /// AI text kept in an edit's
    /// `base_text` goes when its source document may no longer be read by
    /// AI (migration 0030): the approval is withdrawn, an edit holding
    /// nothing else goes, the editor's own wording stays, and edits of
    /// other documents or of confirmed lines are untouched.
    #[test]
    fn ai_text_of_edits_goes_when_the_document_is_retyped() {
        let conn = open_in_memory().unwrap();
        let dev = devices::create(
            &conn,
            1,
            &devices::DeviceInput {
                name: "Washer".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let doc = |n: u8| {
            crate::documents::insert_or_get(
                &conn,
                &crate::documents::NewDocument {
                    space_id: crate::spaces::DEFAULT_SPACE_ID,
                    sha256: format!("{n:064x}"),
                    size: 10,
                    mime: "application/pdf".into(),
                    original_filename: format!("{n}.pdf"),
                    title: None,
                    doc_type: manualhive_core::DocType::Manual,
                    provenance: Default::default(),
                },
            )
            .unwrap()
            .0
            .id
        };
        let (a, b) = (doc(1), doc(2));
        let approve = EditChange {
            approved: Some(true),
            ..Default::default()
        };
        let words = EditChange {
            user_text: Some(Some("Eco: saves water".into())),
            ..Default::default()
        };
        let hide = EditChange {
            hidden: Some(true),
            ..Default::default()
        };
        let e = set_edit_from(&conn, dev, "fn:eco", "Eco mode", Some(a), &approve, None)
            .unwrap()
            .unwrap();
        assert_eq!(e.source_document_id, Some(a));
        set_edit_from(&conn, dev, "fn:quick", "Quick wash", Some(a), &words, None).unwrap();
        set_edit_from(&conn, dev, "fig:7:snow", "Freeze", Some(a), &hide, None).unwrap();
        set_edit_from(&conn, dev, "fn:rinse", "Rinse+", Some(b), &approve, None).unwrap();
        set_edit(&conn, dev, "code:1", "Pump blocked", &words, None).unwrap();
        // Hiding keeps the source with the base text.
        let e = set_edit_from(&conn, dev, "fn:quick", "Quick wash", None, &hide, None)
            .unwrap()
            .unwrap();
        assert_eq!(e.source_document_id, Some(a));

        // A retitle (still a manual) changes nothing.
        conn.execute("UPDATE documents SET title = 'x' WHERE id = ?1", [a])
            .unwrap();
        assert_eq!(edits(&conn, dev).unwrap().len(), 5);
        conn.execute(
            "UPDATE documents SET doc_type = 'receipt' WHERE id = ?1",
            [a],
        )
        .unwrap();
        let ed = edits(&conn, dev).unwrap();
        assert!(!ed.contains_key("fn:eco"), "an approval alone goes");
        let q = &ed["fn:quick"];
        assert_eq!(q.user_text.as_deref(), Some("Eco: saves water"));
        assert!(q.hidden && !q.approved);
        assert_eq!(q.base_text, "", "the AI text is gone");
        let f = &ed["fig:7:snow"];
        assert!(f.hidden && f.base_text.is_empty());
        let r = &ed["fn:rinse"];
        assert!(r.approved && r.base_text == "Rinse+", "another document's");
        assert_eq!(ed["code:1"].base_text, "Pump blocked", "confirmed text");
        let retypes: i64 = conn
            .query_row("SELECT ai_retypes FROM documents WHERE id = ?1", [a], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(retypes, 1);
        // Receipt → warranty paper is no new retype; back to a manual
        // neither; the next retype is.
        for t in ["warranty", "manual", "receipt"] {
            conn.execute("UPDATE documents SET doc_type = ?2 WHERE id = ?1", (a, t))
                .unwrap();
        }
        assert_eq!(crate::ai_text::retypes(&conn, a).unwrap(), 2);
        assert_eq!(crate::ai_text::retype_suffix(&conn, a).unwrap(), "|r2");
        assert_eq!(crate::ai_text::retype_suffix(&conn, b).unwrap(), "");
        // Turned into a link counts too.
        conn.execute("UPDATE documents SET kind = 'link' WHERE id = ?1", [b])
            .unwrap();
        assert_eq!(crate::ai_text::retype_suffix(&conn, b).unwrap(), "|r1");
        assert!(!edits(&conn, dev).unwrap().contains_key("fn:rinse"));
    }
}
