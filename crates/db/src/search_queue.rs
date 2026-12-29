//! The search index work queue (see `migrations/0002_search_queue.sql`).
//!
//! Rows are written by triggers whenever a page's index entry changes; the
//! search indexer reads them with [`pending`], applies them to the Tantivy
//! index, commits, and then deletes exactly the rows it read with
//! [`remove`].

use rusqlite::Connection;

use crate::Result;

/// One queued change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: i64,
    pub document_id: i64,
    /// `None`: the whole document (deleted, linked/unlinked, moved).
    pub page_no: Option<i64>,
}

/// The oldest `limit` queued changes.
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<QueueEntry>> {
    let mut stmt =
        conn.prepare("SELECT id, document_id, page_no FROM search_queue ORDER BY id LIMIT ?1")?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
        let page_no: i64 = r.get(2)?;
        Ok(QueueEntry {
            id: r.get(0)?,
            document_id: r.get(1)?,
            page_no: (page_no > 0).then_some(page_no),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Deletes the given queue rows (those that were re-queued meanwhile have a
/// new id and stay).
pub fn remove(conn: &Connection, ids: &[i64]) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM search_queue WHERE id = ?1")?;
    for id in ids {
        stmt.execute([id])?;
    }
    Ok(())
}

/// Highest queued id (0 when the queue is empty).
pub fn max_id(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT ifnull(max(id), 0) FROM search_queue", [], |r| {
            r.get(0)
        })?,
    )
}

/// Deletes every row up to and including `id` (after a full rebuild that
/// read a snapshot containing those changes).
pub fn clear_up_to(conn: &Connection, id: i64) -> Result<usize> {
    Ok(conn.execute("DELETE FROM search_queue WHERE id <= ?1", [id])?)
}

/// Number of queued changes.
pub fn len(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM search_queue", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{self, NewDocument, Provenance};
    use crate::pages::{self, Code, PageInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::DocType;

    fn keys(conn: &Connection) -> Vec<(i64, Option<i64>)> {
        pending(conn, 100)
            .unwrap()
            .into_iter()
            .map(|e| (e.document_id, e.page_no))
            .collect()
    }

    fn clear(conn: &Connection) {
        clear_up_to(conn, max_id(conn).unwrap()).unwrap();
    }

    #[test]
    fn triggers_queue_every_index_change() {
        let conn = crate::open_in_memory().unwrap();
        let d = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: HOME,
                sha256: "2".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "a.pdf".into(),
                title: None,
                doc_type: DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap()
        .0
        .id;
        assert!(
            keys(&conn).is_empty(),
            "a document without pages queues nothing"
        );

        let page = |no, text: &str| PageInput {
            page_no: no,
            text: text.into(),
            ..Default::default()
        };
        let p1 = pages::upsert(&conn, d, &page(1, "Error E24")).unwrap();
        pages::upsert(&conn, d, &page(2, "Descale")).unwrap();
        assert_eq!(keys(&conn), vec![(d, Some(1)), (d, Some(2))]);
        clear(&conn);

        // Codes and language changes queue the page.
        pages::set_codes(
            &conn,
            p1,
            &[Code {
                raw: "E24".into(),
                normalized: "E24".into(),
            }],
        )
        .unwrap();
        assert_eq!(keys(&conn), vec![(d, Some(1))]);
        clear(&conn);
        pages::set_lang(&conn, p1, Some("en")).unwrap();
        assert_eq!(keys(&conn), vec![(d, Some(1))]);
        clear(&conn);

        // A re-queued key gets a new id, so an indexer that read the old row
        // does not delete the newer change.
        let before = pending(&conn, 10).unwrap();
        assert!(before.is_empty());
        pages::set_lang(&conn, p1, Some("de")).unwrap();
        let first = pending(&conn, 10).unwrap();
        pages::set_lang(&conn, p1, Some("fr")).unwrap();
        remove(&conn, &[first[0].id]).unwrap();
        assert_eq!(keys(&conn), vec![(d, Some(1))]);
        clear(&conn);

        // Links queue the whole document.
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
        assert_eq!(keys(&conn), vec![(d, None)]);
        clear(&conn);
        crate::devices::delete(&conn, dev.id).unwrap();
        assert_eq!(keys(&conn), vec![(d, None)], "cascaded unlink");
        clear(&conn);

        // Truncation and deletion (cascades fire the triggers too).
        pages::truncate(&conn, d, 1).unwrap();
        assert_eq!(keys(&conn), vec![(d, Some(2))]);
        clear(&conn);
        documents::delete(&conn, d).unwrap();
        let k = keys(&conn);
        assert!(k.contains(&(d, None)) && k.contains(&(d, Some(1))), "{k:?}");
        assert_eq!(len(&conn).unwrap(), k.len() as i64);
    }
}
