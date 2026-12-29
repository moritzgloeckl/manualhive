//! Pinned pages: a page of one of a device's documents, saved on the device
//! with a title ("Error codes", "Descaling") and shown as a big button on the
//! device page. Keyed by `(document, page_no)`, so re-processing keeps
//! them. A pin's document must be linked to its device; unlinking removes
//! the device's pins of that document.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found, required};

/// Longest pin title in characters.
pub const MAX_TITLE_CHARS: usize = 120;
/// Most pins per device.
pub const MAX_PINS_PER_DEVICE: i64 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pin {
    pub id: i64,
    pub device_id: i64,
    pub document_id: i64,
    /// 1-based
    pub page_no: i64,
    pub title: String,
    pub sort: i64,
    pub created_by: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A new pin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinInput {
    pub document_id: i64,
    pub page_no: i64,
    pub title: String,
}

/// Changes to a pin (absent fields stay).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PinUpdate {
    pub title: Option<String>,
    pub page_no: Option<i64>,
}

const COLS: &str =
    "id, device_id, document_id, page_no, title, sort, created_by, created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Pin> {
    Ok(Pin {
        id: r.get(0)?,
        device_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        title: r.get(4)?,
        sort: r.get(5)?,
        created_by: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn title(value: &str) -> Result<String> {
    let t = required(value, "title")?;
    if t.chars().count() > MAX_TITLE_CHARS {
        return Err(DbError::Invalid(format!(
            "the title is too long (at most {MAX_TITLE_CHARS} characters)"
        )));
    }
    if t.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "the title must not contain control characters".into(),
        ));
    }
    Ok(t)
}

/// Checks that `page_no` exists in the document (when its page count is
/// known; a document still being processed accepts any page >= 1).
fn check_page(conn: &Connection, document_id: i64, page_no: i64) -> Result<()> {
    if page_no < 1 {
        return Err(DbError::Invalid("page_no must be >= 1".into()));
    }
    let doc = crate::documents::get(conn, document_id)?;
    if let Some(count) = doc.page_count
        && page_no > count
    {
        return Err(DbError::Invalid(format!(
            "page {page_no} does not exist (the document has {count} pages)"
        )));
    }
    Ok(())
}

pub fn get(conn: &Connection, id: i64) -> Result<Pin> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM pinned_pages WHERE id = ?1"),
            [id],
            from_row,
        ),
        "pin",
    )
}

/// Pins a page to a device (appended at the end). The document must be
/// linked to the device.
pub fn create(
    conn: &Connection,
    device_id: i64,
    input: &PinInput,
    created_by: Option<i64>,
) -> Result<Pin> {
    crate::devices::get(conn, device_id)?;
    let title = title(&input.title)?;
    check_page(conn, input.document_id, input.page_no)?;
    let linked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM device_documents WHERE device_id = ?1 AND document_id = ?2)",
        (device_id, input.document_id),
        |r| r.get(0),
    )?;
    if !linked {
        return Err(DbError::Invalid(
            "the document is not linked to this device".into(),
        ));
    }
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM pinned_pages WHERE device_id = ?1",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_PINS_PER_DEVICE {
        return Err(DbError::Invalid(format!(
            "a device can have at most {MAX_PINS_PER_DEVICE} pinned pages"
        )));
    }
    conn.execute(
        "INSERT INTO pinned_pages (device_id, document_id, page_no, title, sort, created_by)
         VALUES (?1, ?2, ?3, ?4,
                 (SELECT ifnull(max(sort), 0) + 1 FROM pinned_pages WHERE device_id = ?1), ?5)",
        (
            device_id,
            input.document_id,
            input.page_no,
            &title,
            created_by,
        ),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Renames a pin and/or points it at another page of the same document.
pub fn update(conn: &Connection, id: i64, u: &PinUpdate) -> Result<Pin> {
    let pin = get(conn, id)?;
    let title = match &u.title {
        Some(t) => title(t)?,
        None => pin.title,
    };
    let page_no = u.page_no.unwrap_or(pin.page_no);
    check_page(conn, pin.document_id, page_no)?;
    conn.execute(
        &format!(
            "UPDATE pinned_pages SET title = ?2, page_no = ?3, updated_at = {NOW_MS} WHERE id = ?1"
        ),
        (id, &title, page_no),
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM pinned_pages WHERE id = ?1", [id])?,
        "pin",
    )
}

/// A device's pins in display order.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Pin>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM pinned_pages WHERE device_id = ?1 ORDER BY sort, id"
    ))?;
    let rows = stmt.query_map([device_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// All pins of a document's pages (on any device), by page.
pub fn for_document(conn: &Connection, document_id: i64) -> Result<Vec<Pin>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM pinned_pages WHERE document_id = ?1 ORDER BY page_no, device_id, sort, id"
    ))?;
    let rows = stmt.query_map([document_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Sets the display order of a device's pins: `ids` must list every pin of
/// the device exactly once.
pub fn reorder(conn: &Connection, device_id: i64, ids: &[i64]) -> Result<Vec<Pin>> {
    crate::devices::get(conn, device_id)?;
    let current = for_device(conn, device_id)?;
    let mut want: Vec<i64> = ids.to_vec();
    want.sort_unstable();
    let mut have: Vec<i64> = current.iter().map(|p| p.id).collect();
    have.sort_unstable();
    if want != have {
        return Err(DbError::Invalid(
            "ids must list every pin of the device exactly once".into(),
        ));
    }
    for (i, id) in ids.iter().enumerate() {
        conn.execute(
            &format!("UPDATE pinned_pages SET sort = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            (id, i64::try_from(i).unwrap_or(i64::MAX) + 1),
        )?;
    }
    for_device(conn, device_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn setup() -> (Connection, i64, i64) {
        let conn = crate::open_in_memory().unwrap();
        let dev = crate::devices::create(
            &conn,
            HOME,
            &crate::devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let (doc, _) = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: HOME,
                sha256: "a".repeat(64),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: "m.pdf".into(),
                title: None,
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        crate::documents::set_pdf_info(&conn, doc.id, 3, None).unwrap();
        (conn, dev.id, doc.id)
    }

    fn input(doc: i64, page: i64, title: &str) -> PinInput {
        PinInput {
            document_id: doc,
            page_no: page,
            title: title.into(),
        }
    }

    #[test]
    fn pins_need_a_linked_document_and_a_real_page() {
        let (conn, dev, doc) = setup();
        let err = create(&conn, dev, &input(doc, 2, "Error codes"), None).unwrap_err();
        assert!(matches!(err, DbError::Invalid(m) if m.contains("not linked")));
        crate::documents::link(&conn, dev, doc).unwrap();
        for (page, t) in [(0, "x"), (4, "x"), (1, "  "), (1, "a\nb")] {
            assert!(
                matches!(
                    create(&conn, dev, &input(doc, page, t), None),
                    Err(DbError::Invalid(_))
                ),
                "{page} {t:?}"
            );
        }
        assert!(matches!(
            create(&conn, dev, &input(doc, 1, &"x".repeat(121)), None),
            Err(DbError::Invalid(_))
        ));
        let a = create(&conn, dev, &input(doc, 2, " Error codes "), None).unwrap();
        assert_eq!((a.title.as_str(), a.page_no, a.sort), ("Error codes", 2, 1));
        let b = create(&conn, dev, &input(doc, 3, "Descaling"), None).unwrap();
        assert_eq!(b.sort, 2);
        assert_eq!(for_device(&conn, dev).unwrap(), vec![a.clone(), b.clone()]);
        assert_eq!(for_document(&conn, doc).unwrap().len(), 2);

        let a2 = update(
            &conn,
            a.id,
            &PinUpdate {
                title: Some("Codes".into()),
                page_no: Some(3),
            },
        )
        .unwrap();
        assert_eq!((a2.title.as_str(), a2.page_no), ("Codes", 3));
        assert!(matches!(
            update(
                &conn,
                a.id,
                &PinUpdate {
                    page_no: Some(9),
                    ..Default::default()
                }
            ),
            Err(DbError::Invalid(_))
        ));

        let order = reorder(&conn, dev, &[b.id, a.id]).unwrap();
        assert_eq!(order.iter().map(|p| p.id).collect::<Vec<_>>(), [b.id, a.id]);
        for bad in [&[b.id][..], &[a.id, a.id], &[a.id, b.id, 999]] {
            assert!(matches!(reorder(&conn, dev, bad), Err(DbError::Invalid(_))));
        }

        delete(&conn, b.id).unwrap();
        assert!(matches!(delete(&conn, b.id), Err(DbError::NotFound(_))));
        // Unlinking removes the device's pins of that document.
        crate::documents::unlink(&conn, dev, doc).unwrap();
        assert!(for_device(&conn, dev).unwrap().is_empty());
    }
}
