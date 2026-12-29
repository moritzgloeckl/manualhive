//! Page notes: short Markdown texts a household adds to a document page
//! ("We use 2 tablets, not 1"). Stored as written; the UI shows them as plain
//! text (never as HTML). Keyed by `(document, page_no)`.
//!
//! Device notes ("Filter: Claris Smart, bought at the hardware store") live
//! in the same table with a device and no document. Whole-document notes
//! (document, no page) are not used.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found};

/// Longest note body in characters.
pub const MAX_BODY_CHARS: usize = 10_000;
/// Most notes per document page.
pub const MAX_NOTES_PER_PAGE: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    pub id: i64,
    /// Device notes: the device (page notes: null).
    pub device_id: Option<i64>,
    /// Page notes: the document (device notes: null).
    pub document_id: Option<i64>,
    /// Page notes: the page, 1-based (device notes: null).
    pub page_no: Option<i64>,
    /// Markdown source, shown as plain text.
    pub body: String,
    pub author_id: Option<i64>,
    /// Display name (or username) of the author, if the user still exists.
    pub author: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteInput {
    pub page_no: i64,
    pub body: String,
}

const SELECT: &str = "SELECT n.id, n.device_id, n.document_id, n.page_no, n.body, n.author_id,
        coalesce(u.display_name, u.username), n.created_at, n.updated_at
     FROM notes n LEFT JOIN users u ON u.id = n.author_id";

/// Page notes and device notes (not whole-document notes).
const KNOWN: &str =
    "(n.page_no IS NOT NULL OR (n.device_id IS NOT NULL AND n.document_id IS NULL))";
/// The same, for statements without the `n` alias.
const KNOWN_BARE: &str = "(page_no IS NOT NULL OR (device_id IS NOT NULL AND document_id IS NULL))";
/// Most notes per device.
pub const MAX_NOTES_PER_DEVICE: i64 = 50;

fn from_row(r: &Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: r.get(0)?,
        device_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        body: r.get(4)?,
        author_id: r.get(5)?,
        author: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

/// Normalizes line endings, trims, and checks length and characters.
fn body(value: &str) -> Result<String> {
    let b = value.replace("\r\n", "\n").replace('\r', "\n");
    let b = b.trim();
    if b.is_empty() {
        return Err(DbError::Invalid("the note must not be empty".into()));
    }
    if b.chars().count() > MAX_BODY_CHARS {
        return Err(DbError::Invalid(format!(
            "the note is too long (at most {MAX_BODY_CHARS} characters)"
        )));
    }
    if b.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(DbError::Invalid(
            "the note must not contain control characters".into(),
        ));
    }
    Ok(b.to_owned())
}

pub fn get(conn: &Connection, id: i64) -> Result<Note> {
    found(
        conn.query_row(
            &format!("{SELECT} WHERE n.id = ?1 AND {KNOWN}"),
            [id],
            from_row,
        ),
        "note",
    )
}

/// Adds a note to page `input.page_no` of a document.
pub fn create(
    conn: &Connection,
    document_id: i64,
    input: &NoteInput,
    author_id: Option<i64>,
) -> Result<Note> {
    let doc = crate::documents::get(conn, document_id)?;
    if input.page_no < 1 {
        return Err(DbError::Invalid("page_no must be >= 1".into()));
    }
    if let Some(count) = doc.page_count
        && input.page_no > count
    {
        return Err(DbError::Invalid(format!(
            "page {} does not exist (the document has {count} pages)",
            input.page_no
        )));
    }
    let body = body(&input.body)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM notes WHERE document_id = ?1 AND page_no = ?2",
        (document_id, input.page_no),
        |r| r.get(0),
    )?;
    if count >= MAX_NOTES_PER_PAGE {
        return Err(DbError::Invalid(format!(
            "a page can have at most {MAX_NOTES_PER_PAGE} notes"
        )));
    }
    conn.execute(
        "INSERT INTO notes (document_id, page_no, body, author_id) VALUES (?1, ?2, ?3, ?4)",
        (document_id, input.page_no, &body, author_id),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Adds a note to a device.
pub fn create_for_device(
    conn: &Connection,
    device_id: i64,
    text: &str,
    author_id: Option<i64>,
) -> Result<Note> {
    crate::devices::get(conn, device_id)?;
    let body = body(text)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM notes WHERE device_id = ?1 AND document_id IS NULL",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_NOTES_PER_DEVICE {
        return Err(DbError::Invalid(format!(
            "a device can have at most {MAX_NOTES_PER_DEVICE} notes"
        )));
    }
    conn.execute(
        "INSERT INTO notes (device_id, body, author_id) VALUES (?1, ?2, ?3)",
        (device_id, &body, author_id),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// The notes of a device, oldest first.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Note>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE n.device_id = ?1 AND n.document_id IS NULL ORDER BY n.created_at, n.id"
    ))?;
    let rows = stmt.query_map([device_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces the text of a page or device note.
pub fn update(conn: &Connection, id: i64, new_body: &str) -> Result<Note> {
    get(conn, id)?;
    let body = body(new_body)?;
    conn.execute(
        &format!("UPDATE notes SET body = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        (id, &body),
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute(
            &format!("DELETE FROM notes WHERE id = ?1 AND {KNOWN_BARE}"),
            [id],
        )?,
        "note",
    )
}

/// The page notes of a document (optionally of one page), by page, oldest
/// first.
pub fn for_document(
    conn: &Connection,
    document_id: i64,
    page_no: Option<i64>,
) -> Result<Vec<Note>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE n.document_id = ?1 AND n.page_no IS NOT NULL AND (?2 IS NULL OR n.page_no = ?2)
         ORDER BY n.page_no, n.created_at, n.id"
    ))?;
    let rows = stmt.query_map((document_id, page_no), from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::Role;

    #[test]
    fn page_notes_round_trip() {
        let conn = crate::open_in_memory().unwrap();
        let user = crate::users::create(&conn, "anna", Some("Anna"), "x", Role::Editor).unwrap();
        let (doc, _) = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: HOME,
                sha256: "b".repeat(64),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: "m.pdf".into(),
                title: None,
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        crate::documents::set_pdf_info(&conn, doc.id, 2, None).unwrap();
        let input = |page: i64, body: &str| NoteInput {
            page_no: page,
            body: body.into(),
        };
        for (p, b) in [(0, "x"), (3, "x"), (1, " \n "), (1, "a\u{0}b")] {
            assert!(
                matches!(
                    create(&conn, doc.id, &input(p, b), Some(user.id)),
                    Err(DbError::Invalid(_))
                ),
                "{p} {b:?}"
            );
        }
        assert!(matches!(
            create(&conn, 999, &input(1, "x"), None),
            Err(DbError::NotFound(_))
        ));
        let n = create(
            &conn,
            doc.id,
            &input(2, "  Use **2** tablets\r\n<script>x</script>  "),
            Some(user.id),
        )
        .unwrap();
        assert_eq!(n.body, "Use **2** tablets\n<script>x</script>");
        assert_eq!(n.author.as_deref(), Some("Anna"));
        create(&conn, doc.id, &input(1, "first page"), None).unwrap();
        assert_eq!(for_document(&conn, doc.id, None).unwrap().len(), 2);
        assert_eq!(
            for_document(&conn, doc.id, Some(2)).unwrap(),
            vec![n.clone()]
        );
        let n2 = update(&conn, n.id, "Two tablets").unwrap();
        assert_eq!(n2.body, "Two tablets");
        assert!(n2.updated_at >= n.updated_at);
        delete(&conn, n.id).unwrap();
        assert!(matches!(get(&conn, n.id), Err(DbError::NotFound(_))));
        // Deleting the document removes its notes.
        crate::documents::delete(&conn, doc.id).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn device_notes_round_trip() {
        let conn = crate::open_in_memory().unwrap();
        let dev = crate::devices::create(
            &conn,
            HOME,
            &crate::devices::DeviceInput {
                name: "Fridge".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            create_for_device(&conn, dev.id, "  ", None),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            create_for_device(&conn, 999, "x", None),
            Err(DbError::NotFound(_))
        ));
        let n = create_for_device(&conn, dev.id, " Filter: Claris \r\n", None).unwrap();
        assert_eq!(n.body, "Filter: Claris");
        assert_eq!(
            (n.device_id, n.document_id, n.page_no),
            (Some(dev.id), None, None)
        );
        assert_eq!(for_device(&conn, dev.id).unwrap(), vec![n.clone()]);
        assert_eq!(update(&conn, n.id, "Filter: B").unwrap().body, "Filter: B");
        delete(&conn, n.id).unwrap();
        assert!(for_device(&conn, dev.id).unwrap().is_empty());
        // Deleting the device removes its notes.
        create_for_device(&conn, dev.id, "x", None).unwrap();
        crate::devices::delete(&conn, dev.id).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }
}
