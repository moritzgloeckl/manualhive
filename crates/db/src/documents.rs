//! Documents (stored files, content-addressed by SHA-256) and their m:n links
//! to devices. A document with no device link is in the Inbox.

use manualhive_core::{DocKind, DocStatus, DocType, LinkType};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::devices::Device;
use crate::{DbError, Enum, NOW_MS, Result, affected, found, opt_trim, optional, required};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Document {
    pub id: i64,
    pub space_id: i64,
    /// Lowercase hex SHA-256 of the stored bytes.
    pub sha256: String,
    pub size: i64,
    pub mime: String,
    pub original_filename: String,
    pub title: Option<String>,
    pub doc_type: DocType,
    #[serde(flatten)]
    pub provenance: Provenance,
    pub status: DocStatus,
    pub error: Option<String>,
    pub page_count: Option<i64>,
    pub pdf_metadata: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Set when an import source (watch folder, e-mail) created the
    /// document.
    pub import: Option<ImportOrigin>,
    /// `file` (a stored original) or `link` (a web manual or video).
    pub kind: DocKind,
    /// URL, notes, timestamps and snapshot of a link document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<crate::links::LinkInfo>,
    /// The manual finder backend that proposed this document's URL
    /// (`gs1`, `manufacturer`, `manual_beagle`, `eprel`).
    pub found_by: Option<String>,
    /// The document this one is a newer revision of (the old one is
    /// kept).
    pub previous_version_id: Option<i64>,
    /// The newest document imported as a newer revision of this one
    /// ("newer version available").
    pub newer_version_id: Option<i64>,
    /// Where an integration import came from (`paperless:12`,
    /// `homebox:<item>/<attachment>`).
    pub external_ref: Option<String>,
    /// The Paperless-ngx document a `paperless` document links to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paperless: Option<crate::integrations::PaperlessLink>,
}

/// Finder backends a document can have been found by.
pub const FINDER_SOURCES: [&str; 4] = ["gs1", "manufacturer", "manual_beagle", "eprel"];

/// Which import source brought a document, for the Inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOrigin {
    /// `watch`, `email`, `paperless` or `homebox`.
    pub source: String,
    /// "E-mail from x, subject y" / "Watch folder: Dishwasher/manual.pdf".
    pub detail: String,
    /// A device name to suggest (the watch folder's subfolder).
    pub device_hint: Option<String>,
}

/// Where a document came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Provenance {
    pub source_url: Option<String>,
    /// ms since epoch
    pub retrieved_at: Option<i64>,
    pub official: bool,
    pub link_type: Option<LinkType>,
}

/// A newly stored file.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDocument {
    pub space_id: i64,
    pub sha256: String,
    pub size: i64,
    pub mime: String,
    pub original_filename: String,
    pub title: Option<String>,
    pub doc_type: DocType,
    pub provenance: Provenance,
}

/// Editable document metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentMeta {
    pub title: Option<String>,
    pub doc_type: DocType,
    #[serde(flatten)]
    pub provenance: Provenance,
}

const BASE_COLS: &str = "id, space_id, sha256, size, mime, original_filename, title, doc_type, \
                    source_url, retrieved_at, official, link_type, status, error, page_count, \
                    pdf_metadata, created_at, updated_at, import_source, import_detail, \
                    device_hint, kind, found_by, previous_version_id, external_ref";

/// The columns [`from_row`] reads, for `FROM documents` (no alias).
static COLS: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{BASE_COLS}, {}", newer_version("documents")));

/// The newest document that names `alias` as its previous version.
fn newer_version(alias: &str) -> String {
    format!("(SELECT max(nv.id) FROM documents nv WHERE nv.previous_version_id = {alias}.id)")
}

fn from_row(r: &Row<'_>) -> rusqlite::Result<Document> {
    let pdf_metadata: Option<String> = r.get(15)?;
    Ok(Document {
        id: r.get(0)?,
        space_id: r.get(1)?,
        sha256: r.get(2)?,
        size: r.get(3)?,
        mime: r.get(4)?,
        original_filename: r.get(5)?,
        title: r.get(6)?,
        doc_type: r.get::<_, Enum<DocType>>(7)?.0,
        provenance: Provenance {
            source_url: r.get(8)?,
            retrieved_at: r.get(9)?,
            official: r.get(10)?,
            link_type: r.get::<_, Option<Enum<LinkType>>>(11)?.map(|e| e.0),
        },
        status: r.get::<_, Enum<DocStatus>>(12)?.0,
        error: r.get(13)?,
        page_count: r.get(14)?,
        pdf_metadata: pdf_metadata.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        import: match r.get::<_, Option<String>>(18)? {
            Some(source) => Some(ImportOrigin {
                source,
                detail: r.get::<_, Option<String>>(19)?.unwrap_or_default(),
                device_hint: r.get(20)?,
            }),
            None => None,
        },
        kind: r.get::<_, Enum<DocKind>>(21)?.0,
        link: None,
        found_by: r.get(22)?,
        previous_version_id: r.get(23)?,
        external_ref: r.get(24)?,
        newer_version_id: r.get(25)?,
        paperless: None,
    })
}

/// Fills in the link part of link and Paperless documents.
fn with_links(conn: &Connection, docs: Vec<Document>) -> Result<Vec<Document>> {
    docs.into_iter().map(|d| with_link(conn, d)).collect()
}

fn with_link(conn: &Connection, mut d: Document) -> Result<Document> {
    match d.kind {
        DocKind::Link => d.link = crate::links::info(conn, d.id)?,
        DocKind::Paperless => d.paperless = crate::integrations::paperless_link(conn, d.id)?,
        DocKind::File => {}
    }
    Ok(d)
}

pub use manualhive_core::store::is_sha256_hex;

/// Inserts a document, or returns the existing one with the same SHA-256
/// (content dedupe). The flag is `true` when a new row was created.
pub fn insert_or_get(conn: &Connection, d: &NewDocument) -> Result<(Document, bool)> {
    insert_or_get_from(conn, d, None)
}

/// [`insert_or_get`] for an import source: a new document records `origin`
/// (an existing one keeps what it had).
pub fn insert_or_get_from(
    conn: &Connection,
    d: &NewDocument,
    origin: Option<&ImportOrigin>,
) -> Result<(Document, bool)> {
    if let Some(o) = origin
        && !matches!(
            o.source.as_str(),
            "watch" | "email" | "paperless" | "homebox"
        )
    {
        return Err(DbError::Invalid("unknown import source".into()));
    }
    let cut = |s: &str, max: usize| -> String { s.trim().chars().take(max).collect() };
    let sha = d.sha256.to_ascii_lowercase();
    if !is_sha256_hex(&sha) {
        return Err(DbError::Invalid("sha256 must be 64 hex characters".into()));
    }
    if d.size < 0 {
        return Err(DbError::Invalid("size must not be negative".into()));
    }
    let filename = required(&d.original_filename, "original_filename")?;
    let n = conn.execute(
        "INSERT INTO documents (space_id, sha256, size, mime, original_filename, title,
             doc_type, source_url, retrieved_at, official, link_type, import_source,
             import_detail, device_hint)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT (sha256) DO NOTHING",
        params![
            d.space_id,
            sha,
            d.size,
            d.mime,
            filename,
            opt_trim(d.title.as_deref()),
            d.doc_type.as_str(),
            opt_trim(d.provenance.source_url.as_deref()),
            d.provenance.retrieved_at,
            d.provenance.official,
            d.provenance.link_type.map(LinkType::as_str),
            origin.map(|o| o.source.as_str()),
            origin.map(|o| cut(&o.detail, 500)),
            origin
                .and_then(|o| o.device_hint.as_deref())
                .map(|h| cut(h, 200))
                .filter(|h| !h.is_empty()),
        ],
    )?;
    let doc = get_by_sha256(conn, &sha)?.ok_or(DbError::NotFound("document"))?;
    Ok((doc, n == 1))
}

pub fn get(conn: &Connection, id: i64) -> Result<Document> {
    let d = found(
        conn.query_row(
            &format!("SELECT {} FROM documents WHERE id = ?1", *COLS),
            [id],
            from_row,
        ),
        "document",
    )?;
    with_link(conn, d)
}

pub fn get_by_sha256(conn: &Connection, sha256: &str) -> Result<Option<Document>> {
    optional(conn.query_row(
        &format!("SELECT {} FROM documents WHERE sha256 = ?1", *COLS),
        [sha256.to_ascii_lowercase()],
        from_row,
    ))?
    .map(|d| with_link(conn, d))
    .transpose()
}

pub fn update_meta(conn: &Connection, id: i64, m: &DocumentMeta) -> Result<Document> {
    let current = get(conn, id)?;
    if current.kind == DocKind::Link {
        // A link document's provenance is its URL (changed through
        // `links::update`); title and type are edited here.
        if !crate::links::is_link_type(m.doc_type) {
            return Err(DbError::Invalid(
                "a link document is a web manual or a video".into(),
            ));
        }
        conn.execute(
            &format!(
                "UPDATE documents SET title = ?2, doc_type = ?3, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![id, opt_trim(m.title.as_deref()), m.doc_type.as_str()],
        )?;
        crate::links::refresh_page(conn, id)?;
        return get(conn, id);
    }
    // A source URL edited by hand is no longer what the finder proposed.
    let new_url = opt_trim(m.provenance.source_url.as_deref());
    if current.provenance.source_url.as_deref() != new_url.as_deref() {
        conn.execute(
            "UPDATE documents SET found_by = NULL WHERE id = ?1",
            params![id],
        )?;
    }
    let n = conn.execute(
        &format!(
            "UPDATE documents SET title = ?2, doc_type = ?3, source_url = ?4, retrieved_at = ?5,
                 official = ?6, link_type = ?7, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            opt_trim(m.title.as_deref()),
            m.doc_type.as_str(),
            opt_trim(m.provenance.source_url.as_deref()),
            m.provenance.retrieved_at,
            m.provenance.official,
            m.provenance.link_type.map(LinkType::as_str),
        ],
    )?;
    affected(n, "document")?;
    get(conn, id)
}

/// Records which finder backend proposed the document (see
/// [`FINDER_SOURCES`]).
pub fn set_found_by(conn: &Connection, id: i64, source: &str) -> Result<Document> {
    if !FINDER_SOURCES.contains(&source) {
        return Err(DbError::Invalid(format!(
            "unknown finder source {source:?}"
        )));
    }
    let n = conn.execute(
        &format!("UPDATE documents SET found_by = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        params![id, source],
    )?;
    affected(n, "document")?;
    get(conn, id)
}

/// Updates the processing state (used by the ingest pipeline).
pub fn set_status(
    conn: &Connection,
    id: i64,
    status: DocStatus,
    error: Option<&str>,
) -> Result<()> {
    affected(
        conn.execute(
            &format!(
                "UPDATE documents SET status = ?2, error = ?3, updated_at = {NOW_MS} WHERE id = ?1"
            ),
            params![id, status.as_str(), error],
        )?,
        "document",
    )
}

/// Records page count and PDF metadata extracted by the ingest pipeline.
pub fn set_pdf_info(
    conn: &Connection,
    id: i64,
    page_count: i64,
    pdf_metadata: Option<&Value>,
) -> Result<()> {
    let meta = pdf_metadata.map(serde_json::to_string).transpose()?;
    affected(
        conn.execute(
            &format!(
                "UPDATE documents SET page_count = ?2, pdf_metadata = ?3, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![id, page_count, meta],
        )?,
        "document",
    )
}

/// Deletes the document row with its pages, codes, TOC, links, pins, notes
/// and jobs. House essentials pointing at it keep their text but lose the
/// page reference (document and page number both become NULL). Run it in a
/// transaction. Removing the stored file is the caller's job; documents are
/// unique by SHA-256, so no other row refers to the same stored file.
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE house_essentials SET page_no = NULL, updated_at = {NOW_MS}
             WHERE document_id = ?1"
        ),
        [id],
    )?;
    affected(
        conn.execute("DELETE FROM documents WHERE id = ?1", [id])?,
        "document",
    )
}

/// Links a document to a device (idempotent). Both must be in the same
/// space: an Inbox document is moved first with [`move_unlinked`], by a
/// caller that checked who may move it.
pub fn link(conn: &Connection, device_id: i64, document_id: i64) -> Result<()> {
    let device = crate::devices::get(conn, device_id)?;
    let doc = get(conn, document_id)?;
    if device.space_id != doc.space_id {
        return Err(DbError::Invalid(
            "device and document are in different spaces".into(),
        ));
    }
    conn.execute(
        "INSERT INTO device_documents (device_id, document_id) VALUES (?1, ?2)
         ON CONFLICT DO NOTHING",
        (device_id, document_id),
    )?;
    Ok(())
}

/// Moves a document that is linked to no device (an Inbox document) to
/// `space_id`. Refused ([`DbError::Invalid`]) while a device uses it: such
/// a document moves with its device. What stays behind no longer points
/// into it: house essentials of other spaces, and the tasks, notes and
/// code cards of devices in other spaces keep their text but lose the
/// document and page. Version links across spaces are cut (the newer or
/// older revision stays where it is). AI rows of devices in other
/// spaces that rest on it go as when it can no longer be read by AI
/// (migration 0030): key functions are deleted, cheat sheet approvals of
/// its text are withdrawn (an edit that held nothing else goes) and the
/// edits forget it. The search index follows through the `search_queue`
/// triggers. Run it in a transaction.
pub fn move_unlinked(conn: &Connection, document_id: i64, space_id: i64) -> Result<()> {
    let doc = get(conn, document_id)?;
    if doc.space_id == space_id {
        return Ok(());
    }
    crate::spaces::get(conn, space_id)?;
    let linked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM device_documents WHERE document_id = ?1)",
        [document_id],
        |r| r.get(0),
    )?;
    if linked {
        return Err(DbError::Invalid(
            "device and document are in different spaces".into(),
        ));
    }
    conn.execute(
        &format!(
            "UPDATE house_essentials SET document_id = NULL, page_no = NULL,
                 updated_at = {NOW_MS}
             WHERE document_id = ?1 AND space_id <> ?2"
        ),
        (document_id, space_id),
    )?;
    let elsewhere = "(SELECT space_id FROM devices v WHERE v.id = device_id) IS NOT ?2";
    conn.execute(
        &format!(
            "UPDATE maintenance_tasks SET document_id = NULL, page_no = NULL
             WHERE document_id = ?1 AND {elsewhere}"
        ),
        (document_id, space_id),
    )?;
    for table in ["notes", "code_cards"] {
        conn.execute(
            &format!(
                "UPDATE {table} SET document_id = NULL, page_no = NULL
                 WHERE document_id = ?1 AND device_id IS NOT NULL AND {elsewhere}"
            ),
            (document_id, space_id),
        )?;
    }
    // Revisions: newer ones elsewhere forget it, and it forgets an older
    // one that stays behind.
    conn.execute(
        "UPDATE documents SET previous_version_id = NULL
         WHERE previous_version_id = ?1 AND space_id <> ?2",
        (document_id, space_id),
    )?;
    conn.execute(
        "UPDATE documents SET previous_version_id = NULL
         WHERE id = ?1 AND (SELECT p.space_id FROM documents p
                             WHERE p.id = documents.previous_version_id) <> ?2",
        (document_id, space_id),
    )?;
    conn.execute(
        &format!("DELETE FROM ai_cheat_functions WHERE document_id = ?1 AND {elsewhere}"),
        (document_id, space_id),
    )?;
    conn.execute(
        &format!(
            "DELETE FROM cheat_sheet_edits
             WHERE source_document_id = ?1 AND user_text IS NULL AND hidden = 0 AND {elsewhere}"
        ),
        (document_id, space_id),
    )?;
    conn.execute(
        &format!(
            "UPDATE cheat_sheet_edits SET base_text = '', approved = 0, source_document_id = NULL
             WHERE source_document_id = ?1 AND {elsewhere}"
        ),
        (document_id, space_id),
    )?;
    conn.execute(
        &format!("UPDATE documents SET space_id = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        (document_id, space_id),
    )?;
    Ok(())
}

/// Removes a link and the device's pinned pages of that document (the
/// device's own code cards keep their text but lose their page link);
/// returns whether a link existed.
pub fn unlink(conn: &Connection, device_id: i64, document_id: i64) -> Result<bool> {
    conn.execute(
        "DELETE FROM pinned_pages WHERE device_id = ?1 AND document_id = ?2",
        (device_id, document_id),
    )?;
    conn.execute(
        "UPDATE code_cards SET document_id = NULL, page_no = NULL
          WHERE device_id = ?1 AND document_id = ?2 AND origin = 'user'",
        (device_id, document_id),
    )?;
    Ok(conn.execute(
        "DELETE FROM device_documents WHERE device_id = ?1 AND document_id = ?2",
        (device_id, document_id),
    )? == 1)
}

fn query_docs(conn: &Connection, sql: &str, param: i64) -> Result<Vec<Document>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([param], from_row)?;
    with_links(conn, rows.collect::<rusqlite::Result<_>>()?)
}

/// Documents linked to a device.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Document>> {
    let cols = prefixed("d");
    query_docs(
        conn,
        &format!(
            "SELECT {cols} FROM documents d
             JOIN device_documents dd ON dd.document_id = d.id
             WHERE dd.device_id = ?1 ORDER BY dd.sort, d.id"
        ),
        device_id,
    )
}

/// Devices a document is linked to.
pub fn devices_of(conn: &Connection, document_id: i64) -> Result<Vec<Device>> {
    let cols = crate::devices::COLS
        .split(", ")
        .map(|c| format!("v.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT {cols} FROM devices v
         JOIN device_documents dd ON dd.device_id = v.id
         WHERE dd.document_id = ?1 ORDER BY v.id"
    ))?;
    let rows = stmt.query_map([document_id], crate::devices::from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every document of every space, by id (mirror, export, backup).
pub fn all(conn: &Connection) -> Result<Vec<Document>> {
    let mut stmt = conn.prepare(&format!("SELECT {} FROM documents ORDER BY id", *COLS))?;
    let rows = stmt.query_map([], from_row)?;
    with_links(conn, rows.collect::<rusqlite::Result<_>>()?)
}

/// Every device–document link as `(device_id, document_id)`, per device in
/// display order.
pub fn all_links(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT device_id, document_id FROM device_documents
         ORDER BY device_id, sort, document_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// All documents of a space, newest first.
pub fn list(conn: &Connection, space_id: i64) -> Result<Vec<Document>> {
    list_in(conn, &[space_id])
}

/// [`list`] for several spaces.
pub fn list_in(conn: &Connection, spaces: &[i64]) -> Result<Vec<Document>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM documents WHERE {} ORDER BY created_at DESC, id DESC",
        *COLS,
        crate::spaces::in_list("space_id", spaces)
    ))?;
    let rows = stmt.query_map([], from_row)?;
    with_links(conn, rows.collect::<rusqlite::Result<_>>()?)
}

/// One page of the Inbox, newest first (by id): at most `limit` documents
/// with an id below `before` (all when `None`).
pub fn inbox_page(
    conn: &Connection,
    space_id: i64,
    limit: usize,
    before: Option<i64>,
) -> Result<Vec<Document>> {
    inbox_page_in(conn, &[space_id], limit, before)
}

/// [`inbox_page`] for several spaces.
pub fn inbox_page_in(
    conn: &Connection,
    spaces: &[i64],
    limit: usize,
    before: Option<i64>,
) -> Result<Vec<Document>> {
    let cols = prefixed("d");
    let mut stmt = conn.prepare(&format!(
        "SELECT {cols} FROM documents d
         WHERE {} AND d.id < ?1
           AND NOT EXISTS (SELECT 1 FROM device_documents dd WHERE dd.document_id = d.id)
         ORDER BY d.id DESC LIMIT ?2",
        crate::spaces::in_list("d.space_id", spaces)
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![before.unwrap_or(i64::MAX), limit], from_row)?;
    with_links(conn, rows.collect::<rusqlite::Result<_>>()?)
}

/// Number of documents in the Inbox.
pub fn inbox_count(conn: &Connection, space_id: i64) -> Result<i64> {
    inbox_count_in(conn, &[space_id])
}

/// [`inbox_count`] for several spaces.
pub fn inbox_count_in(conn: &Connection, spaces: &[i64]) -> Result<i64> {
    Ok(conn.query_row(
        &format!(
            "SELECT count(*) FROM documents d WHERE {}
               AND NOT EXISTS (SELECT 1 FROM device_documents dd WHERE dd.document_id = d.id)",
            crate::spaces::in_list("d.space_id", spaces)
        ),
        [],
        |r| r.get(0),
    )?)
}

fn prefixed(alias: &str) -> String {
    let base = BASE_COLS
        .split(", ")
        .map(|c| format!("{alias}.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{base}, {}", newer_version(alias))
}

/// Records that `newer` is a newer revision of `older`.
pub fn set_previous_version(conn: &Connection, newer: i64, older: i64) -> Result<Document> {
    if newer == older {
        return Err(DbError::Invalid(
            "a document cannot be its own previous version".into(),
        ));
    }
    let n = conn.execute(
        &format!(
            "UPDATE documents SET previous_version_id = ?2, updated_at = {NOW_MS} WHERE id = ?1"
        ),
        params![newer, older],
    )?;
    affected(n, "document")?;
    get(conn, newer)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    pub(crate) fn new_doc(sha_byte: char) -> NewDocument {
        NewDocument {
            space_id: HOME,
            sha256: sha_byte.to_string().repeat(64),
            size: 1234,
            mime: "application/pdf".into(),
            original_filename: "Bosch_SMV4HCX48E_manual_de.pdf".into(),
            title: None,
            doc_type: DocType::Manual,
            provenance: Provenance::default(),
        }
    }

    #[test]
    fn dedupe_by_sha256() {
        let conn = crate::open_in_memory().unwrap();
        let (a, created) = insert_or_get(&conn, &new_doc('a')).unwrap();
        assert!(created);
        assert_eq!(a.status, DocStatus::Pending);
        let mut again = new_doc('a');
        again.sha256 = again.sha256.to_uppercase();
        again.original_filename = "copy.pdf".into();
        let (b, created) = insert_or_get(&conn, &again).unwrap();
        assert!(!created);
        assert_eq!(a, b);
        let mut bad = new_doc('a');
        bad.sha256 = "xyz".into();
        assert!(matches!(
            insert_or_get(&conn, &bad),
            Err(DbError::Invalid(_))
        ));
    }

    #[test]
    fn metadata_status_and_provenance() {
        let conn = crate::open_in_memory().unwrap();
        let mut nd = new_doc('b');
        nd.provenance = Provenance {
            source_url: Some("https://media3.bosch-home.com/manual.pdf".into()),
            retrieved_at: Some(1_700_000_000_000),
            official: true,
            link_type: Some(LinkType::Manual),
        };
        let (d, _) = insert_or_get(&conn, &nd).unwrap();
        assert_eq!(d.provenance, nd.provenance);

        let m = DocumentMeta {
            title: Some("Gebrauchsanleitung".into()),
            doc_type: DocType::QuickGuide,
            provenance: Provenance::default(),
        };
        let d = update_meta(&conn, d.id, &m).unwrap();
        assert_eq!(d.doc_type, DocType::QuickGuide);
        assert!(!d.provenance.official);

        set_status(&conn, d.id, DocStatus::Failed, Some("broken xref")).unwrap();
        let meta = serde_json::json!({"Title": "SMV4", "Producer": "x"});
        set_pdf_info(&conn, d.id, 48, Some(&meta)).unwrap();
        let d = get(&conn, d.id).unwrap();
        assert_eq!(d.status, DocStatus::Failed);
        assert_eq!(d.error.as_deref(), Some("broken xref"));
        assert_eq!(d.page_count, Some(48));
        assert_eq!(d.pdf_metadata, Some(meta));

        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["doc_type"], "quick_guide");
        assert_eq!(json["status"], "failed");
        assert_eq!(json["official"], false);
    }

    #[test]
    fn links_and_inbox() {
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
        let (a, _) = insert_or_get(&conn, &new_doc('a')).unwrap();
        let (b, _) = insert_or_get(&conn, &new_doc('b')).unwrap();
        assert_eq!(inbox_page(&conn, HOME, 100, None).unwrap().len(), 2);
        link(&conn, dev.id, a.id).unwrap();
        link(&conn, dev.id, a.id).unwrap(); // idempotent
        let inbox_ids: Vec<i64> = inbox_page(&conn, HOME, 100, None)
            .unwrap()
            .iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(inbox_ids, vec![b.id]);
        assert_eq!(for_device(&conn, dev.id).unwrap(), vec![a.clone()]);
        assert_eq!(devices_of(&conn, a.id).unwrap()[0].id, dev.id);
        assert!(unlink(&conn, dev.id, a.id).unwrap());
        assert!(!unlink(&conn, dev.id, a.id).unwrap());
        assert_eq!(inbox_page(&conn, HOME, 100, None).unwrap().len(), 2);
        // Pages: newest first, cursor by id.
        let first: Vec<i64> = inbox_page(&conn, HOME, 1, None)
            .unwrap()
            .iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(first, vec![b.id]);
        let rest: Vec<i64> = inbox_page(&conn, HOME, 5, Some(b.id))
            .unwrap()
            .iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(rest, vec![a.id]);
        assert_eq!(inbox_count(&conn, HOME).unwrap(), 2);

        let flat = crate::spaces::create(&conn, "Flat").unwrap();
        let mut other = new_doc('c');
        other.space_id = flat.id;
        let (c, _) = insert_or_get(&conn, &other).unwrap();
        assert_eq!(inbox_page(&conn, flat.id, 100, None).unwrap().len(), 1);
        assert_eq!(inbox_count(&conn, flat.id).unwrap(), 1);
        // Linking never moves a document across spaces; an Inbox document
        // is moved explicitly first (the server checks who may), and
        // a house essential of the space it leaves no longer points at it.
        let ess = crate::essentials::create(
            &conn,
            flat.id,
            &crate::essentials::EssentialInput {
                title: "Main water valve".into(),
                document_id: Some(c.id),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            link(&conn, dev.id, c.id),
            Err(DbError::Invalid(_))
        ));
        assert_eq!(get(&conn, c.id).unwrap().space_id, flat.id);
        move_unlinked(&conn, c.id, HOME).unwrap();
        link(&conn, dev.id, c.id).unwrap();
        assert_eq!(get(&conn, c.id).unwrap().space_id, HOME);
        assert_eq!(inbox_count(&conn, flat.id).unwrap(), 0);
        let ess = crate::essentials::get(&conn, ess.id).unwrap();
        assert_eq!(
            (ess.document_id, ess.title.as_str()),
            (None, "Main water valve")
        );
        // A document already filed in another space stays there.
        let flat_dev = crate::devices::create(
            &conn,
            flat.id,
            &crate::devices::DeviceInput {
                name: "Flat boiler".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut d = new_doc('d');
        d.space_id = flat.id;
        let (d, _) = insert_or_get(&conn, &d).unwrap();
        link(&conn, flat_dev.id, d.id).unwrap();
        assert!(matches!(
            link(&conn, dev.id, d.id),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            move_unlinked(&conn, d.id, HOME),
            Err(DbError::Invalid(_))
        ));
        assert_eq!(get(&conn, d.id).unwrap().space_id, flat.id);
    }

    /// A moved Inbox document leaves no pointer behind in
    /// the space it left: revisions, cheat sheet edits and AI key
    /// functions of devices there.
    #[test]
    fn a_move_cuts_pointers_across_spaces() {
        let conn = crate::open_in_memory().unwrap();
        let flat = crate::spaces::create(&conn, "Flat").unwrap();
        let flat_dev = crate::devices::create(
            &conn,
            flat.id,
            &crate::devices::DeviceInput {
                name: "Flat boiler".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let in_flat = |c: char| {
            let mut n = new_doc(c);
            n.space_id = flat.id;
            insert_or_get(&conn, &n).unwrap().0
        };
        let older = in_flat('a');
        let moving = in_flat('b');
        let newer = in_flat('c');
        let kept = in_flat('d');
        conn.execute(
            "UPDATE documents SET previous_version_id = ?1 WHERE id = ?2",
            (older.id, moving.id),
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET previous_version_id = ?1 WHERE id = ?2",
            (moving.id, newer.id),
        )
        .unwrap();
        conn.execute(
            "UPDATE documents SET previous_version_id = ?1 WHERE id = ?2",
            (older.id, kept.id),
        )
        .unwrap();
        // The flat device's AI key function and cheat sheet lines rest on
        // the document (it was linked once and unlinked since).
        conn.execute(
            "INSERT INTO ai_cheat_functions (device_id, document_id, page_no, ord, name,
                 description, quote, model_id, prompt_version, generated_at)
             VALUES (?1, ?2, 1, 0, 'Eco', 'Saves energy', 'Eco saves energy', 'm', 1, 0)",
            (flat_dev.id, moving.id),
        )
        .unwrap();
        for (key, user_text) in [("fn:eco", None), ("fn:quick", Some("Quick wash"))] {
            conn.execute(
                "INSERT INTO cheat_sheet_edits (device_id, line_key, user_text, approved,
                     base_text, edited_at, source_document_id)
                 VALUES (?1, ?2, ?3, 1, 'AI text', 0, ?4)",
                (flat_dev.id, key, user_text, moving.id),
            )
            .unwrap();
        }
        move_unlinked(&conn, moving.id, HOME).unwrap();

        let prev = |id: i64| get(&conn, id).unwrap().previous_version_id;
        assert_eq!(prev(moving.id), None);
        assert_eq!(prev(newer.id), None);
        assert_eq!(prev(kept.id), Some(older.id));
        let functions: i64 = conn
            .query_row("SELECT count(*) FROM ai_cheat_functions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(functions, 0);
        let edits: Vec<(String, String, bool, Option<i64>)> = conn
            .prepare(
                "SELECT line_key, base_text, approved, source_document_id
                 FROM cheat_sheet_edits ORDER BY line_key",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            edits,
            vec![("fn:quick".to_owned(), String::new(), false, None)]
        );

        // Moving back within one space changes nothing else.
        let home2 = new_doc('e');
        let (e, _) = insert_or_get(&conn, &home2).unwrap();
        conn.execute(
            "UPDATE documents SET previous_version_id = ?1 WHERE id = ?2",
            (moving.id, e.id),
        )
        .unwrap();
        move_unlinked(&conn, moving.id, HOME).unwrap();
        assert_eq!(prev(e.id), Some(moving.id));
    }
}
