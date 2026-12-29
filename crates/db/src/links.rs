//! Link documents: web manuals and videos kept as documents without a
//! stored file. A link document is a `documents` row with `kind = 'link'`,
//! a random `sha256` that names no store file, one `document_links` row
//! (URL, notes, timestamps, optional snapshot) and exactly one page row
//! (page 1) whose text makes it searchable (see [`page_text`]).

use manualhive_core::links::{self, MAX_LABEL_CHARS, MAX_SECONDS, MAX_TIMESTAMPS, Provider};
use manualhive_core::{DocKind, DocType};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::documents::{self, Document, Provenance};
use crate::pages::{self, PageInput};
use crate::{DbError, NOW_MS, Result, affected, opt_trim};

/// Mime type recorded for link documents.
pub const LINK_MIME: &str = "text/uri-list";
/// Longest notes (characters).
pub const MAX_NOTES_CHARS: usize = 10_000;
/// Snapshot text kept for search (bytes).
pub const MAX_SNAPSHOT_TEXT: usize = 200_000;

/// One timestamp of a video ("Descaling — 3:12").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamp {
    pub seconds: u32,
    #[serde(default)]
    pub label: String,
}

/// A timestamp as shown: with its display time and deep link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimestampView {
    pub seconds: u32,
    pub label: String,
    /// "3:12"
    pub time: String,
    /// The link that starts the video there.
    pub url: String,
}

/// The saved copy of a web page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub sha256: String,
    pub size: i64,
    /// ms since epoch
    pub taken_at: i64,
}

/// The link part of a link document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkInfo {
    pub url: String,
    pub provider: Provider,
    pub notes: String,
    pub timestamps: Vec<TimestampView>,
    pub snapshot: Option<Snapshot>,
}

/// A new link document.
#[derive(Debug, Clone, Default)]
pub struct NewLink {
    pub space_id: i64,
    pub url: String,
    pub title: Option<String>,
    pub notes: String,
    pub timestamps: Vec<Timestamp>,
    /// `None`: chosen from the URL (video for YouTube/Vimeo/video files,
    /// else web manual).
    pub doc_type: Option<DocType>,
}

/// Replacement values of a link document.
#[derive(Debug, Clone)]
pub struct LinkUpdate {
    pub url: String,
    pub title: Option<String>,
    pub notes: String,
    pub timestamps: Vec<Timestamp>,
    pub doc_type: DocType,
}

/// Whether a document type fits a link document.
pub fn is_link_type(t: DocType) -> bool {
    matches!(t, DocType::WebManual | DocType::Video)
}

/// The canonical (parsed, re-serialized) form of a link URL.
pub fn canonical_url(raw: &str) -> Result<url::Url> {
    links::parse_link_url(raw).map_err(DbError::Invalid)
}

fn check_timestamps(list: &[Timestamp]) -> Result<Vec<Timestamp>> {
    if list.len() > MAX_TIMESTAMPS {
        return Err(DbError::Invalid(format!(
            "at most {MAX_TIMESTAMPS} timestamps per link"
        )));
    }
    list.iter()
        .map(|t| {
            if t.seconds > MAX_SECONDS {
                return Err(DbError::Invalid("a timestamp is too long".into()));
            }
            let label = t.label.trim();
            if label.chars().count() > MAX_LABEL_CHARS {
                return Err(DbError::Invalid(format!(
                    "timestamp labels can have at most {MAX_LABEL_CHARS} characters"
                )));
            }
            Ok(Timestamp {
                seconds: t.seconds,
                label: label.to_owned(),
            })
        })
        .collect()
}

fn check_notes(notes: &str) -> Result<String> {
    let notes = notes.trim();
    if notes.chars().count() > MAX_NOTES_CHARS {
        return Err(DbError::Invalid(format!(
            "notes can have at most {MAX_NOTES_CHARS} characters"
        )));
    }
    Ok(notes.to_owned())
}

/// The document type for a link: `asked` if it fits, else from the URL.
fn link_doc_type(asked: Option<DocType>, url: &url::Url) -> Result<DocType> {
    match asked {
        Some(t) if is_link_type(t) => Ok(t),
        Some(_) => Err(DbError::Invalid(
            "a link document is a web manual or a video".into(),
        )),
        None => Ok(if links::provider(url).is_video(url) {
            DocType::Video
        } else {
            DocType::WebManual
        }),
    }
}

/// A title for a link without one: host and path ("example.com/manuals/x").
pub fn fallback_title(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or("").trim_start_matches("www.");
    let path = url.path().trim_end_matches('/');
    let s = format!("{host}{path}");
    s.chars().take(200).collect()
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

/// Finds the link document of `url` (canonical form) in `space_id`, if
/// any. The same URL may be saved once per space: looking further
/// would tell a member of one space what another space saved.
pub fn find_by_url(conn: &Connection, space_id: i64, url: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT l.document_id FROM document_links l JOIN documents d ON d.id = l.document_id
             WHERE l.url = ?1 AND d.space_id = ?2 ORDER BY l.document_id LIMIT 1",
            params![url, space_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Creates a link document (with its page row), or returns the existing
/// document of the same URL in the same space. The flag is `true` for a
/// new document.
pub fn create(conn: &Connection, l: &NewLink) -> Result<(Document, bool)> {
    let url = canonical_url(&l.url)?;
    let url_s = url.to_string();
    if let Some(id) = find_by_url(conn, l.space_id, &url_s)? {
        return Ok((documents::get(conn, id)?, false));
    }
    let doc_type = link_doc_type(l.doc_type, &url)?;
    let timestamps = check_timestamps(&l.timestamps)?;
    let notes = check_notes(&l.notes)?;
    let title = opt_trim(l.title.as_deref()).unwrap_or_else(|| fallback_title(&url));
    let filename: String = format!("{}.url", fallback_title(&url))
        .chars()
        .take(250)
        .collect();
    let id: i64 = conn.query_row(
        "INSERT INTO documents (space_id, sha256, size, mime, original_filename, title,
             doc_type, source_url, retrieved_at, kind, status, page_count)
         VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?7, NULL, 'link', 'ready', 1)
         RETURNING id",
        params![
            l.space_id,
            random_key()?,
            LINK_MIME,
            filename,
            title,
            doc_type.as_str(),
            url_s,
        ],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO document_links (document_id, url, notes, timestamps)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, url_s, notes, serde_json::to_string(&timestamps)?],
    )?;
    refresh_page(conn, id)?;
    Ok((documents::get(conn, id)?, true))
}

/// Replaces URL, title, notes, timestamps and type of a link document.
/// 409-style [`DbError::Conflict`] when another link has the URL.
pub fn update(conn: &Connection, id: i64, u: &LinkUpdate) -> Result<Document> {
    let doc = documents::get(conn, id)?;
    if doc.kind != DocKind::Link {
        return Err(DbError::Invalid("not a link document".into()));
    }
    let url = canonical_url(&u.url)?;
    let url_s = url.to_string();
    if find_by_url(conn, doc.space_id, &url_s)?.is_some_and(|other| other != id) {
        return Err(DbError::Conflict(
            "another link document in this space has this URL".into(),
        ));
    }
    let doc_type = link_doc_type(Some(u.doc_type), &url)?;
    let timestamps = check_timestamps(&u.timestamps)?;
    let notes = check_notes(&u.notes)?;
    let title = opt_trim(u.title.as_deref()).unwrap_or_else(|| fallback_title(&url));
    conn.execute(
        &format!(
            "UPDATE documents SET title = ?2, doc_type = ?3, source_url = ?4,
                 updated_at = {NOW_MS} WHERE id = ?1"
        ),
        params![id, title, doc_type.as_str(), url_s],
    )?;
    conn.execute(
        &format!(
            "UPDATE document_links SET url = ?2, notes = ?3, timestamps = ?4,
                 updated_at = {NOW_MS} WHERE document_id = ?1"
        ),
        params![id, url_s, notes, serde_json::to_string(&timestamps)?],
    )?;
    refresh_page(conn, id)?;
    documents::get(conn, id)
}

/// Records a snapshot (stored file `sha256`, its size and readable text);
/// returns the previous snapshot's hash (the caller removes that file when
/// nothing else uses it).
pub fn set_snapshot(
    conn: &Connection,
    id: i64,
    sha256: &str,
    size: i64,
    text: &str,
) -> Result<Option<String>> {
    if !manualhive_core::store::is_sha256_hex(sha256) {
        return Err(DbError::Invalid(
            "snapshot hash must be 64 hex characters".into(),
        ));
    }
    let old = snapshot_sha(conn, id)?;
    let text = cut_bytes(text, MAX_SNAPSHOT_TEXT);
    affected(
        conn.execute(
            &format!(
                "UPDATE document_links SET snapshot_sha256 = ?2, snapshot_size = ?3,
                     snapshot_at = {NOW_MS}, snapshot_text = ?4, updated_at = {NOW_MS}
                 WHERE document_id = ?1"
            ),
            params![id, sha256, size, text],
        )?,
        "link document",
    )?;
    refresh_page(conn, id)?;
    Ok(old.filter(|o| o != sha256))
}

/// Removes the snapshot; returns its hash.
pub fn clear_snapshot(conn: &Connection, id: i64) -> Result<Option<String>> {
    let old = snapshot_sha(conn, id)?;
    affected(
        conn.execute(
            &format!(
                "UPDATE document_links SET snapshot_sha256 = NULL, snapshot_size = NULL,
                     snapshot_at = NULL, snapshot_text = '', updated_at = {NOW_MS}
                 WHERE document_id = ?1"
            ),
            [id],
        )?,
        "link document",
    )?;
    refresh_page(conn, id)?;
    Ok(old)
}

/// The snapshot hash of a link document (`NotFound` for other documents).
pub fn snapshot_sha(conn: &Connection, id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT snapshot_sha256 FROM document_links WHERE document_id = ?1",
        [id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(DbError::NotFound("link document"))
}

/// Every snapshot file in use (backup, store checks).
pub fn all_snapshots(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT snapshot_sha256 FROM document_links
         WHERE snapshot_sha256 IS NOT NULL ORDER BY snapshot_sha256",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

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

struct Row {
    url: String,
    notes: String,
    timestamps: Vec<Timestamp>,
    snapshot: Option<Snapshot>,
    snapshot_text: String,
}

fn load_row(conn: &Connection, id: i64) -> Result<Option<Row>> {
    conn.query_row(
        "SELECT url, notes, timestamps, snapshot_sha256, snapshot_size, snapshot_at,
                snapshot_text
           FROM document_links WHERE document_id = ?1",
        [id],
        |r| {
            let ts: String = r.get(2)?;
            let sha: Option<String> = r.get(3)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                ts,
                sha,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
            ))
        },
    )
    .optional()?
    .map(|(url, notes, ts, sha, size, at, snapshot_text)| {
        Ok(Row {
            url,
            notes,
            timestamps: serde_json::from_str(&ts)?,
            snapshot: sha.map(|sha256| Snapshot {
                sha256,
                size: size.unwrap_or(0),
                taken_at: at.unwrap_or(0),
            }),
            snapshot_text,
        })
    })
    .transpose()
}

/// The link part of document `id` (`None` when it is not a link document).
pub fn info(conn: &Connection, id: i64) -> Result<Option<LinkInfo>> {
    let Some(row) = load_row(conn, id)? else {
        return Ok(None);
    };
    let parsed = url::Url::parse(&row.url).ok();
    let provider = parsed.as_ref().map_or(Provider::Web, links::provider);
    let timestamps = row
        .timestamps
        .iter()
        .map(|t| TimestampView {
            seconds: t.seconds,
            label: t.label.clone(),
            time: links::format_timestamp(t.seconds),
            url: parsed
                .as_ref()
                .map_or_else(|| row.url.clone(), |u| links::deep_link(u, t.seconds)),
        })
        .collect();
    Ok(Some(LinkInfo {
        url: row.url,
        provider,
        notes: row.notes,
        timestamps,
        snapshot: row.snapshot,
    }))
}

/// The searchable text of a link document: title, URL host and path words,
/// timestamp labels with their times, notes, then the snapshot's text.
pub fn page_text(title: &str, url: &str, notes: &str, ts: &[Timestamp], snapshot: &str) -> String {
    let mut out = String::new();
    out.push_str(title.trim());
    out.push('\n');
    out.push_str(url);
    out.push('\n');
    for t in ts {
        out.push_str(&t.label);
        out.push(' ');
        out.push_str(&links::format_timestamp(t.seconds));
        out.push('\n');
    }
    if !notes.trim().is_empty() {
        out.push_str(notes.trim());
        out.push('\n');
    }
    if !snapshot.trim().is_empty() {
        out.push('\n');
        out.push_str(snapshot.trim());
        out.push('\n');
    }
    out
}

/// The owner-entered text of a link document: its title, URL, notes and
/// timestamp labels (not the snapshot's text, which is the web page's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerText {
    pub document_id: i64,
    pub title: Option<String>,
    pub url: String,
    pub notes: String,
    pub labels: Vec<String>,
}

impl OwnerText {
    /// Every part, for checking them all.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.title
            .as_deref()
            .into_iter()
            .chain([self.url.as_str(), self.notes.as_str()])
            .chain(self.labels.iter().map(String::as_str))
    }
}

/// The owner-entered text of every link document.
pub fn owner_texts(conn: &Connection) -> Result<Vec<OwnerText>> {
    let mut stmt = conn.prepare(
        "SELECT l.document_id, d.title, l.url, l.notes, l.timestamps
           FROM document_links l JOIN documents d ON d.id = l.document_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(document_id, title, url, notes, ts)| {
            let ts: Vec<Timestamp> = serde_json::from_str(&ts)?;
            Ok(OwnerText {
                document_id,
                title,
                url,
                notes,
                labels: ts.into_iter().map(|t| t.label).collect(),
            })
        })
        .collect()
}

/// The page text of link document `id` ([`page_text`]) rebuilt with every
/// owner-entered part passed through `scrub` (title, URL, notes, timestamp
/// labels; the snapshot's text is kept). `None` when `id` is not a link.
pub fn page_text_scrubbed(
    conn: &Connection,
    id: i64,
    scrub: &dyn Fn(&str) -> String,
) -> Result<Option<String>> {
    let Some(row) = load_row(conn, id)? else {
        return Ok(None);
    };
    let title: Option<String> =
        conn.query_row("SELECT title FROM documents WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    let timestamps: Vec<Timestamp> = row
        .timestamps
        .iter()
        .map(|t| Timestamp {
            seconds: t.seconds,
            label: scrub(&t.label),
        })
        .collect();
    let text = page_text(
        &scrub(title.as_deref().unwrap_or("")),
        &scrub(&row.url),
        &scrub(&row.notes),
        &timestamps,
        &row.snapshot_text,
    );
    // Cleaned like the stored page text (see `pages::upsert`).
    Ok(Some(manualhive_core::clean_text(&text).into_owned()))
}

/// Rewrites the page row of a link document from its current values (the
/// search queue triggers re-index it) and stores the codes found in it.
pub fn refresh_page(conn: &Connection, id: i64) -> Result<()> {
    let Some(row) = load_row(conn, id)? else {
        return Err(DbError::NotFound("link document"));
    };
    let title: Option<String> =
        conn.query_row("SELECT title FROM documents WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    let text = page_text(
        title.as_deref().unwrap_or(""),
        &row.url,
        &row.notes,
        &row.timestamps,
        &row.snapshot_text,
    );
    let page_id = pages::upsert(
        conn,
        id,
        &PageInput {
            page_no: 1,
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
    Ok(())
}

/// Provenance of a link document: its URL.
pub fn provenance(url: &str) -> Provenance {
    Provenance {
        source_url: Some(url.to_owned()),
        ..Provenance::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn conn() -> Connection {
        crate::open_in_memory().unwrap()
    }

    fn new(url: &str) -> NewLink {
        NewLink {
            space_id: HOME,
            url: url.into(),
            title: Some("Descaling video".into()),
            notes: "Use citric acid".into(),
            timestamps: vec![Timestamp {
                seconds: 192,
                label: "Descaling".into(),
            }],
            doc_type: None,
        }
    }

    #[test]
    fn owner_text_and_scrubbed_page_text() {
        let conn = conn();
        let mut l = new("https://example.com/manual");
        l.notes = "Paid SECRET".into();
        l.timestamps[0].label = "SECRET part".into();
        let (doc, _) = create(&conn, &l).unwrap();
        let owners = owner_texts(&conn).unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(
            owners[0].parts().collect::<Vec<_>>(),
            vec![
                "Descaling video",
                "https://example.com/manual",
                "Paid SECRET",
                "SECRET part"
            ]
        );
        let scrub = |s: &str| s.replace("SECRET", "[x]");
        let text = page_text_scrubbed(&conn, doc.id, &scrub).unwrap().unwrap();
        assert!(
            !text.contains("SECRET") && text.contains("Paid [x]"),
            "{text}"
        );
        let stored = pages::get(&conn, doc.id, 1).unwrap().text;
        assert_eq!(text, stored.replace("SECRET", "[x]"));
        assert_eq!(page_text_scrubbed(&conn, 999, &scrub).unwrap(), None);
    }

    #[test]
    fn create_dedupes_by_url_and_builds_the_page() {
        let c = conn();
        let (doc, created) = create(&c, &new("https://youtu.be/abc")).unwrap();
        assert!(created);
        assert_eq!(doc.kind, DocKind::Link);
        assert_eq!(doc.doc_type, DocType::Video);
        assert_eq!(doc.page_count, Some(1));
        let link = doc.link.as_ref().unwrap();
        assert_eq!(link.provider, Provider::Youtube);
        assert_eq!(link.timestamps[0].url, "https://youtu.be/abc?t=192");
        assert_eq!(link.timestamps[0].time, "3:12");
        let page = pages::get(&c, doc.id, 1).unwrap();
        assert!(page.text.contains("Descaling 3:12"), "{}", page.text);
        assert!(page.text.contains("citric acid"));
        let (again, created) = create(&c, &new(" https://youtu.be/abc ")).unwrap();
        assert!(!created);
        assert_eq!(again.id, doc.id);
    }

    #[test]
    fn update_checks_url_conflicts_and_types() {
        let c = conn();
        let (a, _) = create(&c, &new("https://example.com/a")).unwrap();
        assert_eq!(a.doc_type, DocType::WebManual);
        let (b, _) = create(&c, &new("https://example.com/b")).unwrap();
        let mut u = LinkUpdate {
            url: "https://example.com/a".into(),
            title: Some("B".into()),
            notes: String::new(),
            timestamps: vec![],
            doc_type: DocType::WebManual,
        };
        assert!(matches!(update(&c, b.id, &u), Err(DbError::Conflict(_))));
        u.url = "https://example.com/c".into();
        u.doc_type = DocType::Manual;
        assert!(matches!(update(&c, b.id, &u), Err(DbError::Invalid(_))));
        u.doc_type = DocType::Video;
        let b = update(&c, b.id, &u).unwrap();
        assert_eq!(
            b.provenance.source_url.as_deref(),
            Some("https://example.com/c")
        );
        assert_eq!(b.title.as_deref(), Some("B"));
        assert!(pages::get(&c, b.id, 1).unwrap().text.starts_with("B\n"));
    }

    #[test]
    fn snapshots_replace_and_clear() {
        let c = conn();
        let (a, _) = create(&c, &new("https://example.com/a")).unwrap();
        let s1 = "a".repeat(64);
        let s2 = "b".repeat(64);
        assert_eq!(
            set_snapshot(&c, a.id, &s1, 10, "boiler pressure").unwrap(),
            None
        );
        assert!(
            pages::get(&c, a.id, 1)
                .unwrap()
                .text
                .contains("boiler pressure")
        );
        assert_eq!(
            set_snapshot(&c, a.id, &s2, 11, "x").unwrap(),
            Some(s1.clone())
        );
        assert_eq!(all_snapshots(&c).unwrap(), vec![s2.clone()]);
        assert_eq!(clear_snapshot(&c, a.id).unwrap(), Some(s2));
        assert!(all_snapshots(&c).unwrap().is_empty());
        assert!(matches!(snapshot_sha(&c, 9999), Err(DbError::NotFound(_))));
    }
}
