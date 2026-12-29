//! Paperless-ngx and Homebox and Home Assistant: the
//! admin's settings, the write-only secrets, Paperless-linked documents and
//! the Homebox item or Home Assistant device of a device.
//!
//! Settings are JSON under [`PAPERLESS_KEY`] / [`HOMEBOX_KEY`]; the secrets
//! (Paperless API token, Homebox password or token) are kept under their
//! own keys and are never returned: the views only say whether one is set.

use manualhive_core::DocType;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::documents::{self, Document};
use crate::pages::{self, PageInput};
use crate::{DbError, NOW_MS, Result, affected, opt_trim, settings};

/// Settings key of [`PaperlessSettings`].
pub const PAPERLESS_KEY: &str = "paperless";
/// Settings key of the Paperless API token (never returned).
pub const PAPERLESS_TOKEN: &str = "paperless_token";
/// Settings key of [`HomeboxSettings`].
pub const HOMEBOX_KEY: &str = "homebox";
/// Settings key of the Homebox password (never returned).
pub const HOMEBOX_PASSWORD: &str = "homebox_password";
/// Settings key of a Homebox API token (never returned; used instead of
/// signing in with the password when set).
pub const HOMEBOX_TOKEN: &str = "homebox_token";

/// Settings key of [`HomeAssistantSettings`].
pub const HA_KEY: &str = "home_assistant";
/// Settings key of the Home Assistant long-lived access token (never
/// returned).
pub const HA_TOKEN: &str = "home_assistant_token";

/// Settings key of the MCP token the Home Assistant app publishes to Home
/// Assistant through the Supervisor's discovery (never returned).
pub const HA_APP_MCP_TOKEN: &str = "ha_app_mcp_token";

/// Settings key of the password for the WebDAV server the PDF folder is
/// pushed to (never returned).
pub const WEBDAV_PASSWORD: &str = "webdav_password";

const SECRETS: [&str; 6] = [
    PAPERLESS_TOKEN,
    HOMEBOX_PASSWORD,
    HOMEBOX_TOKEN,
    HA_TOKEN,
    HA_APP_MCP_TOKEN,
    WEBDAV_PASSWORD,
];

/// Mime type recorded for Paperless-linked documents until the file was
/// seen.
pub const PAPERLESS_MIME: &str = "application/pdf";
/// Most page text kept from Paperless's content (bytes, all pages).
pub const MAX_CONTENT_BYTES: usize = 2 * 1024 * 1024;
/// Most pages made from Paperless's content.
pub const MAX_PAGES: usize = 2000;

/// The Paperless-ngx server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaperlessSettings {
    /// Base URL (`http://paperless.lan:8000`); `None`: not set up.
    pub url: Option<String>,
}

/// The Homebox server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeboxSettings {
    /// Base URL (`http://homebox.lan:7745`); `None`: not set up.
    pub url: Option<String>,
    /// The account signed in with (with [`HOMEBOX_PASSWORD`]).
    pub username: Option<String>,
}

/// The Home Assistant server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeAssistantSettings {
    /// Base URL (`http://homeassistant.local:8123`); `None`: not set up.
    pub url: Option<String>,
}

pub fn home_assistant(conn: &Connection) -> Result<HomeAssistantSettings> {
    Ok(settings::get(conn, HA_KEY)?.unwrap_or_default())
}

pub fn set_home_assistant(conn: &Connection, s: &HomeAssistantSettings) -> Result<()> {
    settings::set(conn, HA_KEY, s)
}

pub fn paperless(conn: &Connection) -> Result<PaperlessSettings> {
    Ok(settings::get(conn, PAPERLESS_KEY)?.unwrap_or_default())
}

pub fn set_paperless(conn: &Connection, s: &PaperlessSettings) -> Result<()> {
    settings::set(conn, PAPERLESS_KEY, s)
}

pub fn homebox(conn: &Connection) -> Result<HomeboxSettings> {
    Ok(settings::get(conn, HOMEBOX_KEY)?.unwrap_or_default())
}

pub fn set_homebox(conn: &Connection, s: &HomeboxSettings) -> Result<()> {
    settings::set(conn, HOMEBOX_KEY, s)
}

fn check_secret_key(key: &str) -> Result<()> {
    if SECRETS.contains(&key) {
        Ok(())
    } else {
        Err(DbError::Invalid(format!(
            "not an integration secret: {key}"
        )))
    }
}

/// A write-only secret's stored value (for the integration itself only).
pub fn secret(conn: &Connection, key: &str) -> Result<Option<String>> {
    check_secret_key(key)?;
    Ok(settings::get::<String>(conn, key)?.filter(|s| !s.is_empty()))
}

/// Stores (`Some`, non-empty) or removes (`None` or empty) a secret.
pub fn set_secret(conn: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    check_secret_key(key)?;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => settings::set(conn, key, v),
        None => settings::delete(conn, key).map(|_| ()),
    }
}

// ------------------------------------------------- Paperless links --

/// The Paperless part of a `paperless` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PaperlessLink {
    pub paperless_id: i64,
    /// The Paperless server (scheme://host:port) the link points to.
    pub origin: String,
}

/// A new Paperless-linked document.
#[derive(Debug, Clone)]
pub struct NewPaperlessLink {
    pub space_id: i64,
    pub paperless_id: i64,
    pub origin: String,
    pub title: String,
    pub original_filename: String,
    pub doc_type: DocType,
    /// Paperless's content text (pages separated by form feeds).
    pub content: String,
    pub mime: Option<String>,
}

/// The Paperless part of document `id` (`None` for other documents).
pub fn paperless_link(conn: &Connection, id: i64) -> Result<Option<PaperlessLink>> {
    Ok(conn
        .query_row(
            "SELECT paperless_id, origin FROM document_paperless WHERE document_id = ?1",
            [id],
            |r| {
                Ok(PaperlessLink {
                    paperless_id: r.get(0)?,
                    origin: r.get(1)?,
                })
            },
        )
        .optional()?)
}

/// The document linking Paperless document `paperless_id`, if any.
pub fn find_paperless_link(conn: &Connection, paperless_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT document_id FROM document_paperless WHERE paperless_id = ?1",
            [paperless_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The document imported from `external_ref` (`paperless:12`, ...), if any.
pub fn find_external(conn: &Connection, external_ref: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM documents WHERE external_ref = ?1 ORDER BY id LIMIT 1",
            [external_ref],
            |r| r.get(0),
        )
        .optional()?)
}

/// Records where an integration import came from.
pub fn set_external_ref(conn: &Connection, id: i64, external_ref: &str) -> Result<()> {
    let r = external_ref.trim();
    if r.is_empty() || r.len() > 300 {
        return Err(DbError::Invalid("invalid external reference".into()));
    }
    affected(
        conn.execute(
            &format!("UPDATE documents SET external_ref = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            params![id, r],
        )?,
        "document",
    )
}

fn random_key() -> Result<String> {
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| DbError::Invalid(format!("no randomness: {e}")))?;
    Ok(bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// Cuts `s` to at most `max` bytes on a character boundary.
fn cut_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Paperless's content split into pages (at form feeds, as OCRmyPDF and
/// pdftotext separate them), capped at [`MAX_CONTENT_BYTES`] and
/// [`MAX_PAGES`]; at least one (possibly empty) page.
pub fn content_pages(content: &str) -> Vec<String> {
    let content = cut_bytes(content, MAX_CONTENT_BYTES);
    let mut pages: Vec<String> = content.split('\u{c}').map(str::to_owned).collect();
    // A trailing form feed ends the last page; it starts none.
    if pages.len() > 1 && pages.last().is_some_and(|p| p.trim().is_empty()) {
        pages.pop();
    }
    pages.truncate(MAX_PAGES);
    if pages.is_empty() {
        pages.push(String::new());
    }
    pages
}

/// Writes the page rows of a Paperless document from its content (the
/// search queue triggers index them) and the codes found on them.
fn write_pages(conn: &Connection, id: i64, content: &str) -> Result<i64> {
    let list = content_pages(content);
    let count = i64::try_from(list.len()).unwrap_or(i64::MAX);
    for (i, text) in list.into_iter().enumerate() {
        let page_no = i64::try_from(i).unwrap_or(i64::MAX) + 1;
        let page_id = pages::upsert(
            conn,
            id,
            &PageInput {
                page_no,
                text: text.clone(),
                has_text_layer: true,
                ..PageInput::default()
            },
        )?;
        let mut codes: Vec<pages::Code> = Vec::new();
        for c in manualhive_core::extract_codes(&text) {
            if !codes.iter().any(|x| x.normalized == c.normalized) {
                codes.push(pages::Code {
                    raw: c.raw,
                    normalized: c.normalized,
                });
            }
        }
        pages::set_codes(conn, page_id, &codes)?;
    }
    pages::truncate(conn, id, count)?;
    Ok(count)
}

/// Creates a Paperless-linked document (no stored file; pages from the
/// content), or returns the existing link of the same Paperless document.
/// The flag is `true` for a new document.
pub fn create_paperless_link(conn: &Connection, l: &NewPaperlessLink) -> Result<(Document, bool)> {
    if l.paperless_id <= 0 {
        return Err(DbError::Invalid("invalid Paperless document id".into()));
    }
    if let Some(id) = find_paperless_link(conn, l.paperless_id)? {
        return Ok((documents::get(conn, id)?, false));
    }
    let title = opt_trim(Some(&l.title));
    let filename: String = l.original_filename.trim().chars().take(250).collect();
    let filename = if filename.is_empty() {
        format!("paperless-{}.pdf", l.paperless_id)
    } else {
        filename
    };
    let mime = l
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty() && m.len() <= 100)
        .unwrap_or(PAPERLESS_MIME)
        .to_owned();
    let id: i64 = conn.query_row(
        "INSERT INTO documents (space_id, sha256, size, mime, original_filename, title,
             doc_type, kind, status, page_count, import_source, import_detail, external_ref)
         VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, 'paperless', 'ready', 1, 'paperless', ?7, ?8)
         RETURNING id",
        params![
            l.space_id,
            random_key()?,
            mime,
            filename,
            title,
            l.doc_type.as_str(),
            format!("Paperless-ngx document {}", l.paperless_id),
            format!("paperless:{}", l.paperless_id),
        ],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO document_paperless (document_id, paperless_id, origin, mime)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, l.paperless_id, l.origin, l.mime],
    )?;
    let count = write_pages(conn, id, &l.content)?;
    conn.execute(
        "UPDATE documents SET page_count = ?2 WHERE id = ?1",
        params![id, count],
    )?;
    Ok((documents::get(conn, id)?, true))
}

/// Records the file's type and size once it was fetched for viewing.
pub fn set_paperless_file(conn: &Connection, id: i64, mime: &str, size: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE document_paperless SET mime = ?2, updated_at = {NOW_MS} WHERE document_id = ?1"
        ),
        params![id, mime],
    )?;
    conn.execute(
        "UPDATE documents SET mime = ?2, size = ?3 WHERE id = ?1 AND kind = 'paperless'",
        params![id, mime, size],
    )?;
    Ok(())
}

/// Turns Paperless-linked document `id` into a stored file (link → import):
/// the document keeps its id, title, type, devices, pins and notes and gets
/// the stored file's hash, size, type and name; its pages are rebuilt by
/// the ingest pipeline (the caller queues it). [`DbError::Conflict`] when
/// the same file is already another document (the caller then points at
/// that one).
pub fn convert_paperless_link(
    conn: &Connection,
    id: i64,
    sha256: &str,
    size: i64,
    mime: &str,
    filename: &str,
) -> Result<Document> {
    if paperless_link(conn, id)?.is_none() {
        return Err(DbError::Invalid("not a Paperless-linked document".into()));
    }
    if let Some(other) = documents::get_by_sha256(conn, sha256)? {
        return Err(DbError::Conflict(format!(
            "this file is already document {}",
            other.id
        )));
    }
    conn.execute(
        "DELETE FROM document_paperless WHERE document_id = ?1",
        [id],
    )?;
    conn.execute(
        &format!(
            "UPDATE documents SET kind = 'file', sha256 = ?2, size = ?3, mime = ?4,
                 original_filename = ?5, status = 'pending', error = NULL,
                 updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![id, sha256.to_ascii_lowercase(), size, mime, filename],
    )?;
    documents::get(conn, id)
}

/// Every Paperless-linked document's id with its title (for the guest
/// search rules).
pub fn paperless_documents(conn: &Connection) -> Result<Vec<(i64, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT d.id, d.title FROM document_paperless p JOIN documents d ON d.id = p.document_id
         ORDER BY d.id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------- Homebox devices --

/// The Homebox item a device came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HomeboxLink {
    pub item_id: String,
    /// The item's page in Homebox.
    pub url: Option<String>,
}

/// Records the Homebox item of a device ([`DbError::Conflict`] when another
/// device has it).
pub fn set_device_homebox(
    conn: &Connection,
    device_id: i64,
    item_id: &str,
    url: &str,
) -> Result<()> {
    let item = item_id.trim();
    if item.is_empty() || item.len() > 100 {
        return Err(DbError::Invalid("invalid Homebox item id".into()));
    }
    if let Some(other) = device_for_homebox(conn, item)?
        && other != device_id
    {
        return Err(DbError::Conflict(format!(
            "device {other} was already created from this Homebox item"
        )));
    }
    affected(
        conn.execute(
            &format!(
                "UPDATE devices SET homebox_item_id = ?2, homebox_url = ?3, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![device_id, item, opt_trim(Some(url))],
        )?,
        "device",
    )
}

/// The device created from Homebox item `item_id`, if any.
pub fn device_for_homebox(conn: &Connection, item_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM devices WHERE homebox_item_id = ?1",
            [item_id],
            |r| r.get(0),
        )
        .optional()?)
}

// ------------------------------------------ Home Assistant devices --

/// Most bytes of a Home Assistant device id (the registry uses 32 hex
/// digits).
pub const MAX_HA_ID: usize = 100;

/// A Home Assistant device id as stored: trimmed, 1–100 visible ASCII
/// characters.
pub fn valid_ha_id(id: &str) -> Option<String> {
    let id = id.trim();
    (!id.is_empty() && id.len() <= MAX_HA_ID && id.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| id.to_owned())
}

/// Records the Home Assistant device a device stands for
/// ([`DbError::Conflict`] when another device has it; `None` removes it).
pub fn set_device_ha(conn: &Connection, device_id: i64, ha_id: Option<&str>) -> Result<()> {
    let id = match ha_id {
        Some(raw) => {
            let id = valid_ha_id(raw)
                .ok_or_else(|| DbError::Invalid("invalid Home Assistant device id".into()))?;
            if let Some(other) = device_for_ha(conn, &id)?
                && other != device_id
            {
                return Err(DbError::Conflict(format!(
                    "device {other} is already linked to this Home Assistant device"
                )));
            }
            Some(id)
        }
        None => None,
    };
    affected(
        conn.execute(
            &format!("UPDATE devices SET ha_device_id = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            params![device_id, id],
        )?,
        "device",
    )
}

/// The device linked to Home Assistant device `ha_id`, if any.
pub fn device_for_ha(conn: &Connection, ha_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM devices WHERE ha_device_id = ?1",
            [ha_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Per device: how many of its documents are manuals and the like (every
/// type but receipts and warranty papers).
pub fn manual_counts(conn: &Connection) -> Result<std::collections::HashMap<i64, i64>> {
    let mut stmt = conn.prepare(
        "SELECT dd.device_id, COUNT(*) FROM device_documents dd
           JOIN documents d ON d.id = dd.document_id
          WHERE d.doc_type NOT IN ('receipt', 'warranty')
          GROUP BY dd.device_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_separate_and_write_only() {
        let conn = crate::open_in_memory().unwrap();
        assert_eq!(paperless(&conn).unwrap(), PaperlessSettings::default());
        set_secret(&conn, PAPERLESS_TOKEN, Some(" tok ")).unwrap();
        assert_eq!(
            secret(&conn, PAPERLESS_TOKEN).unwrap().as_deref(),
            Some("tok")
        );
        set_secret(&conn, PAPERLESS_TOKEN, Some("")).unwrap();
        assert_eq!(secret(&conn, PAPERLESS_TOKEN).unwrap(), None);
        assert!(secret(&conn, "languages").is_err());
    }

    #[test]
    fn content_is_split_into_pages() {
        assert_eq!(content_pages(""), vec![String::new()]);
        assert_eq!(content_pages("a\u{c}b\u{c}"), vec!["a", "b"]);
        assert_eq!(content_pages("one"), vec!["one"]);
    }

    #[test]
    fn link_convert_and_homebox() {
        let conn = crate::open_in_memory().unwrap();
        let new = NewPaperlessLink {
            space_id: 1,
            paperless_id: 12,
            origin: "http://paperless.lan:8000".into(),
            title: "Dishwasher manual".into(),
            original_filename: "manual.pdf".into(),
            doc_type: DocType::Manual,
            content: "Descale the machine\u{c}Error E24: drain blocked".into(),
            mime: Some("application/pdf".into()),
        };
        let (doc, created) = create_paperless_link(&conn, &new).unwrap();
        assert!(created);
        assert_eq!(doc.kind, manualhive_core::DocKind::Paperless);
        assert_eq!(doc.page_count, Some(2));
        assert_eq!(doc.paperless.as_ref().unwrap().paperless_id, 12);
        assert_eq!(doc.external_ref.as_deref(), Some("paperless:12"));
        assert_eq!(doc.import.as_ref().unwrap().source, "paperless");
        assert!(pages::get(&conn, doc.id, 2).unwrap().text.contains("E24"));
        let (again, created) = create_paperless_link(&conn, &new).unwrap();
        assert!(!created);
        assert_eq!(again.id, doc.id);
        assert_eq!(find_external(&conn, "paperless:12").unwrap(), Some(doc.id));

        let sha = "d".repeat(64);
        let doc =
            convert_paperless_link(&conn, doc.id, &sha, 10, "application/pdf", "m.pdf").unwrap();
        assert_eq!(doc.kind, manualhive_core::DocKind::File);
        assert_eq!(doc.sha256, sha);
        assert!(doc.paperless.is_none());
        assert_eq!(doc.external_ref.as_deref(), Some("paperless:12"));
        assert!(convert_paperless_link(&conn, doc.id, &sha, 10, "x", "y").is_err());

        let dev = crate::devices::create(
            &conn,
            1,
            &crate::devices::DeviceInput {
                name: "Fridge".into(),
                ..Default::default()
            },
        )
        .unwrap();
        set_device_homebox(&conn, dev.id, "abc", "http://hb.lan/item/abc").unwrap();
        assert_eq!(device_for_homebox(&conn, "abc").unwrap(), Some(dev.id));
        let got = crate::devices::get(&conn, dev.id).unwrap();
        assert_eq!(
            got.homebox.unwrap().url.as_deref(),
            Some("http://hb.lan/item/abc")
        );
        let dev2 = crate::devices::create(
            &conn,
            1,
            &crate::devices::DeviceInput {
                name: "Oven".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            set_device_homebox(&conn, dev2.id, "abc", ""),
            Err(DbError::Conflict(_))
        ));

        // Home Assistant device ids: one device each.
        set_device_ha(&conn, dev.id, Some(" 0f1e2d ")).unwrap();
        assert_eq!(device_for_ha(&conn, "0f1e2d").unwrap(), Some(dev.id));
        assert_eq!(
            crate::devices::get(&conn, dev.id)
                .unwrap()
                .ha_device_id
                .as_deref(),
            Some("0f1e2d")
        );
        assert!(matches!(
            set_device_ha(&conn, dev2.id, Some("0f1e2d")),
            Err(DbError::Conflict(_))
        ));
        assert!(set_device_ha(&conn, dev2.id, Some("bad id")).is_err());
        set_device_ha(&conn, dev.id, None).unwrap();
        assert_eq!(device_for_ha(&conn, "0f1e2d").unwrap(), None);
        set_secret(&conn, HA_TOKEN, Some("ha-token")).unwrap();
        assert_eq!(
            secret(&conn, HA_TOKEN).unwrap().as_deref(),
            Some("ha-token")
        );
    }
}
