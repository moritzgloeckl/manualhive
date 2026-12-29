//! House essentials: things not tied to a device (water shut-off, fuse box map,
//! router reset), optionally pointing at a location and/or a document page.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found, required};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Essential {
    pub id: i64,
    pub space_id: i64,
    pub title: String,
    /// Markdown.
    pub body: String,
    pub location_id: Option<i64>,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    pub sort: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Editable fields (create and full update).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EssentialInput {
    pub title: String,
    pub body: String,
    pub location_id: Option<i64>,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    pub sort: i64,
    /// The space a new essential goes to (the API's choice, ignored
    /// by [`create`] and [`update`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_id: Option<i64>,
}

const COLS: &str =
    "id, space_id, title, body, location_id, document_id, page_no, sort, created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Essential> {
    Ok(Essential {
        id: r.get(0)?,
        space_id: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        location_id: r.get(4)?,
        document_id: r.get(5)?,
        page_no: r.get(6)?,
        sort: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

/// Validates references (same space) and returns the trimmed title.
fn check(conn: &Connection, space_id: i64, e: &EssentialInput) -> Result<String> {
    let title = required(&e.title, "title")?;
    if let Some(l) = e.location_id
        && crate::locations::get(conn, l)?.space_id != space_id
    {
        return Err(DbError::NotFound("location"));
    }
    match (e.document_id, e.page_no) {
        (None, Some(_)) => {
            return Err(DbError::Invalid("page_no needs a document_id".into()));
        }
        (_, Some(p)) if p < 1 => return Err(DbError::Invalid("page_no must be >= 1".into())),
        (Some(d), _) if crate::documents::get(conn, d)?.space_id != space_id => {
            return Err(DbError::NotFound("document"));
        }
        _ => {}
    }
    Ok(title)
}

pub fn create(conn: &Connection, space_id: i64, e: &EssentialInput) -> Result<Essential> {
    crate::spaces::get(conn, space_id)?;
    let title = check(conn, space_id, e)?;
    conn.execute(
        "INSERT INTO house_essentials (space_id, title, body, location_id, document_id, page_no, sort)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![space_id, title, e.body, e.location_id, e.document_id, e.page_no, e.sort],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Essential> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM house_essentials WHERE id = ?1"),
            [id],
            from_row,
        ),
        "house essential",
    )
}

pub fn list(conn: &Connection, space_id: i64) -> Result<Vec<Essential>> {
    list_in(conn, &[space_id])
}

/// [`list`] for several spaces.
pub fn list_in(conn: &Connection, spaces: &[i64]) -> Result<Vec<Essential>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM house_essentials WHERE {}
         ORDER BY sort, title COLLATE NOCASE, id",
        crate::spaces::in_list("space_id", spaces)
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces all editable fields.
pub fn update(conn: &Connection, id: i64, e: &EssentialInput) -> Result<Essential> {
    let current = get(conn, id)?;
    let title = check(conn, current.space_id, e)?;
    conn.execute(
        &format!(
            "UPDATE house_essentials SET title = ?2, body = ?3, location_id = ?4,
                 document_id = ?5, page_no = ?6, sort = ?7, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            title,
            e.body,
            e.location_id,
            e.document_id,
            e.page_no,
            e.sort
        ],
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM house_essentials WHERE id = ?1", [id])?,
        "house essential",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    #[test]
    fn crud_and_references() {
        let conn = crate::open_in_memory().unwrap();
        let cellar = crate::locations::create(&conn, HOME, None, "Cellar").unwrap();
        let e = create(
            &conn,
            HOME,
            &EssentialInput {
                title: " Water shut-off ".into(),
                body: "Blue valve behind the boiler".into(),
                location_id: Some(cellar.id),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(e.title, "Water shut-off");
        assert_eq!(list(&conn, HOME).unwrap(), vec![e.clone()]);

        let bad = EssentialInput {
            title: "x".into(),
            page_no: Some(2),
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, e.id, &bad),
            Err(DbError::Invalid(_))
        ));
        let bad = EssentialInput {
            title: "x".into(),
            document_id: Some(99),
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, e.id, &bad),
            Err(DbError::NotFound(_))
        ));
        let bad = EssentialInput::default();
        assert!(matches!(
            create(&conn, HOME, &bad),
            Err(DbError::Invalid(_))
        ));

        let u = update(
            &conn,
            e.id,
            &EssentialInput {
                title: "Main water valve".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(u.location_id, None);
        delete(&conn, e.id).unwrap();
        assert!(matches!(get(&conn, e.id), Err(DbError::NotFound(_))));
        assert!(matches!(delete(&conn, e.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn deleting_the_document_clears_the_page_reference() {
        let conn = crate::open_in_memory().unwrap();
        let (doc, _) = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: HOME,
                sha256: "e".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "fuses.pdf".into(),
                title: None,
                doc_type: manualhive_core::DocType::Other,
                provenance: Default::default(),
            },
        )
        .unwrap();
        let e = create(
            &conn,
            HOME,
            &EssentialInput {
                title: "Fuse box".into(),
                document_id: Some(doc.id),
                page_no: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!((e.document_id, e.page_no), (Some(doc.id), Some(3)));
        crate::documents::delete(&conn, doc.id).unwrap();
        let after = get(&conn, e.id).unwrap();
        assert_eq!((after.document_id, after.page_no), (None, None));
        assert_eq!(after.title, "Fuse box");
        // The essential is still valid input for an update.
        update(
            &conn,
            e.id,
            &EssentialInput {
                title: after.title.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    }
}
