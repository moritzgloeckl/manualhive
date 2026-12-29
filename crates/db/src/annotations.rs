//! Annotations: highlights (a run of words on a page) and sticky
//! notes (a point on a page), stored apart from the PDF. See
//! `migrations/0037_annotations.sql` and [`crate::anchor`].
//!
//! Visibility is decided here only as far as privacy goes: a private
//! annotation is returned to its author alone ([`for_page`],
//! [`for_device`] take the viewer). Spaces and roles are the server's
//! business (the document's space decides).
//!
//! Texts (the note body) are stored as written and shown as plain text.
//! The quote is never taken from the client: it is built from the stored
//! words of the page.

use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::anchor::{self, Rect, TextAnchor};
use crate::pages::WordBox;
use crate::{DbError, Json, NOW_MS, Result, affected, found};

/// Longest note text (characters).
pub const MAX_BODY_CHARS: usize = 2000;
/// Longest highlighted text (characters).
pub const MAX_QUOTE_CHARS: usize = 2000;
/// Most annotations one person may put on one page.
pub const MAX_PER_PAGE: i64 = 100;
/// Most annotations a device's list shows.
pub const MAX_DEVICE_LIST: i64 = 500;
/// Most annotations one document list shows (a list of the whole
/// document, without a page, is bounded too).
pub const MAX_DOCUMENT_LIST: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Highlight,
    Note,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Highlight => "highlight",
            Kind::Note => "note",
        }
    }

    fn parse(s: &str) -> Kind {
        if s == "note" {
            Kind::Note
        } else {
            Kind::Highlight
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Annotation {
    pub id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub kind: Kind,
    /// The note's text (a highlight's optional comment); plain text.
    pub body: String,
    /// Visible to its author only.
    pub private: bool,
    pub author_id: Option<i64>,
    /// Display name (or username) of the author, if the user still exists.
    pub author: Option<String>,
    /// Who last changed it, when that was not the author.
    pub editor_id: Option<i64>,
    /// Display name (or username) of [`Self::editor_id`].
    pub edited_by: Option<String>,
    /// The highlighted words (a note: the word next to it; may be empty).
    pub quote: String,
    /// Highlight: one box per line; note: the box of its word (if any).
    pub rects: Vec<Rect>,
    /// A note's point (0..1, origin top-left).
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// The page was re-processed and the text is no longer found: shown at
    /// the old position.
    pub approximate: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip)]
    pub prefix: String,
    #[serde(skip)]
    pub suffix: String,
    #[serde(skip)]
    pub text_pos: Option<i64>,
}

impl Annotation {
    /// Whether `viewer` may see it: a household one, or their own.
    pub fn visible_to(&self, viewer: i64) -> bool {
        !self.private || self.author_id == Some(viewer)
    }

    fn anchor(&self) -> TextAnchor {
        TextAnchor {
            quote: self.quote.clone(),
            prefix: self.prefix.clone(),
            suffix: self.suffix.clone(),
            pos: self.text_pos.unwrap_or(0),
        }
    }
}

/// A new annotation. A highlight names words `from..to` (half-open, indexes
/// into the page's stored words, as `GET /api/documents/{id}/pages/{n}`
/// returns them) and may repeat their text as `quote` (checked: a page
/// re-processed meanwhile gives a conflict). A note names a point.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAnnotation {
    pub kind: Kind,
    pub page_no: i64,
    #[serde(default)]
    pub from: Option<usize>,
    #[serde(default)]
    pub to: Option<usize>,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub private: bool,
}

/// A change: the text and/or who sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationUpdate {
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub private: Option<bool>,
}

/// The columns [`from_row`] reads, in order (`a`: annotations, `u`: the
/// author, `e`: the editor), and the joins they need.
macro_rules! columns {
    () => {
        "a.id, a.document_id, a.page_no, a.kind, a.body, a.private,
        a.author_id, coalesce(u.display_name, u.username), a.quote, a.rects, a.x, a.y,
        a.approximate, a.created_at, a.updated_at, a.prefix, a.suffix, a.text_pos,
        a.editor_id, coalesce(e.display_name, e.username)"
    };
}
macro_rules! joins {
    () => {
        "LEFT JOIN users u ON u.id = a.author_id LEFT JOIN users e ON e.id = a.editor_id"
    };
}
const COLUMNS: &str = columns!();
const JOINS: &str = joins!();
const SELECT: &str = concat!("SELECT ", columns!(), " FROM annotations a ", joins!());

fn from_row(r: &Row<'_>) -> rusqlite::Result<Annotation> {
    Ok(Annotation {
        id: r.get(0)?,
        document_id: r.get(1)?,
        page_no: r.get(2)?,
        kind: Kind::parse(&r.get::<_, String>(3)?),
        body: r.get(4)?,
        private: r.get(5)?,
        author_id: r.get(6)?,
        author: r.get(7)?,
        quote: r.get(8)?,
        rects: r.get::<_, Json<Vec<Rect>>>(9)?.0,
        x: r.get(10)?,
        y: r.get(11)?,
        approximate: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        prefix: r.get(15)?,
        suffix: r.get(16)?,
        text_pos: r.get(17)?,
        editor_id: r.get(18)?,
        edited_by: r.get(19)?,
    })
}

/// Normalizes line endings, trims, and checks length and characters
/// (no control characters but line breaks and tabs, no bidi overrides or
/// other invisible format characters).
pub fn body(value: &str, required: bool) -> Result<String> {
    let b = value.replace("\r\n", "\n").replace('\r', "\n");
    let b = b.trim();
    if b.is_empty() && required {
        return Err(DbError::Invalid("write the note's text".into()));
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
    if manualhive_core::text::has_format_control(b) {
        return Err(DbError::Invalid(
            "the note must not contain invisible text-direction or format characters".into(),
        ));
    }
    Ok(b.to_owned())
}

/// Any annotation by id (no visibility check).
pub fn get(conn: &Connection, id: i64) -> Result<Annotation> {
    found(
        conn.query_row(&format!("{SELECT} WHERE a.id = ?1"), [id], from_row),
        "annotation",
    )
}

/// The stored words of a page (empty when the page has none or was not
/// extracted yet).
fn page_words(conn: &Connection, document_id: i64, page_no: i64) -> Result<Vec<WordBox>> {
    let words: Option<Json<Vec<WordBox>>> = conn
        .query_row(
            "SELECT words FROM pages WHERE document_id = ?1 AND page_no = ?2",
            (document_id, page_no),
            |r| r.get(0),
        )
        .optional()?;
    Ok(words.map(|w| w.0).unwrap_or_default())
}

fn coordinate(v: Option<f64>, name: &str) -> Result<f64> {
    match v {
        Some(v) if (0.0..=1.0).contains(&v) => Ok(v),
        Some(_) => Err(DbError::Invalid(format!("{name} must lie between 0 and 1"))),
        None => Err(DbError::Invalid(format!("a note needs {name}"))),
    }
}

/// Adds an annotation by `author_id` to a page of a document.
pub fn create(
    conn: &Connection,
    document_id: i64,
    input: &NewAnnotation,
    author_id: i64,
) -> Result<Annotation> {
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
    let body = body(&input.body, input.kind == Kind::Note)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM annotations WHERE document_id = ?1 AND page_no = ?2
             AND author_id = ?3",
        (document_id, input.page_no, author_id),
        |r| r.get(0),
    )?;
    if count >= MAX_PER_PAGE {
        return Err(DbError::Invalid(format!(
            "you can add at most {MAX_PER_PAGE} highlights and notes to one page"
        )));
    }
    let words = page_words(conn, document_id, input.page_no)?;
    let (anchor, rects, point) = match input.kind {
        Kind::Highlight => {
            if input.x.is_some() || input.y.is_some() {
                return Err(DbError::Invalid("a highlight has no point".into()));
            }
            let (Some(from), Some(to)) = (input.from, input.to) else {
                return Err(DbError::Invalid(
                    "a highlight needs the words it covers (from, to)".into(),
                ));
            };
            if words.is_empty() {
                return Err(DbError::Invalid(
                    "this page has no text to highlight; add a sticky note instead".into(),
                ));
            }
            let anchor = anchor::anchor_words(&words, from, to)
                .ok_or_else(|| DbError::Invalid("choose at least one word on the page".into()))?;
            if let Some(q) = &input.quote
                && q.split_whitespace().ne(anchor.quote.split_whitespace())
            {
                return Err(DbError::Conflict(
                    "the page's text changed meanwhile; reload the page and select again".into(),
                ));
            }
            if anchor.quote.chars().count() > MAX_QUOTE_CHARS {
                return Err(DbError::Invalid(format!(
                    "select less text (at most {MAX_QUOTE_CHARS} characters)"
                )));
            }
            let rects = anchor::rects_for(&words, from, to);
            (anchor, rects, None)
        }
        Kind::Note => {
            if input.from.is_some() || input.to.is_some() || input.quote.is_some() {
                return Err(DbError::Invalid(
                    "a sticky note has a point, not words".into(),
                ));
            }
            let x = coordinate(input.x, "x")?;
            let y = coordinate(input.y, "y")?;
            // Anchored to the nearest word when the page has text.
            #[allow(clippy::cast_possible_truncation)]
            let near = anchor::nearest_word(&words, x as f32, y as f32);
            let (anchor, rects) =
                match near.and_then(|i| anchor::anchor_words(&words, i, i + 1).map(|a| (a, i))) {
                    Some((a, i)) => (a, anchor::rects_for(&words, i, i + 1)),
                    None => (TextAnchor::default(), Vec::new()),
                };
            (anchor, rects, Some((x, y)))
        }
    };
    conn.execute(
        "INSERT INTO annotations (document_id, page_no, kind, body, private, author_id,
             quote, prefix, suffix, text_pos, rects, x, y)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        rusqlite::params![
            document_id,
            input.page_no,
            input.kind.as_str(),
            body,
            input.private,
            author_id,
            anchor.quote,
            anchor.prefix,
            anchor.suffix,
            (!anchor.quote.is_empty()).then_some(anchor.pos),
            serde_json::to_string(&rects)?,
            point.map(|p| p.0),
            point.map(|p| p.1),
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Changes the text and/or the privacy of an annotation (the caller has
/// checked who may). `editor` is who changes it: someone other than the
/// author is recorded as its editor; the author rewriting the text clears
/// that (changing only the privacy does not).
pub fn update(
    conn: &Connection,
    id: i64,
    change: &AnnotationUpdate,
    editor: i64,
) -> Result<Annotation> {
    let a = get(conn, id)?;
    let text = match &change.body {
        Some(b) => body(b, a.kind == Kind::Note)?,
        None => a.body.clone(),
    };
    let private = change.private.unwrap_or(a.private);
    if private && a.author_id.is_none() {
        return Err(DbError::Invalid(
            "an annotation without an author cannot be private".into(),
        ));
    }
    if text == a.body && private == a.private {
        return Ok(a);
    }
    // The author's own rewrite makes the words theirs again; changing only
    // the privacy keeps the last editor.
    let editor_id = if a.author_id != Some(editor) {
        Some(editor)
    } else if text != a.body {
        None
    } else {
        a.editor_id
    };
    conn.execute(
        &format!(
            "UPDATE annotations SET body = ?2, private = ?3, editor_id = ?4,
                 updated_at = {NOW_MS} WHERE id = ?1"
        ),
        (id, &text, private, editor_id),
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM annotations WHERE id = ?1", [id])?,
        "annotation",
    )
}

/// The annotations of a document (optionally of one page) that `viewer`
/// may see, by page, oldest first.
pub fn for_page(
    conn: &Connection,
    document_id: i64,
    page_no: Option<i64>,
    viewer: i64,
) -> Result<Vec<Annotation>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE a.document_id = ?1 AND (?2 IS NULL OR a.page_no = ?2)
             AND (a.private = 0 OR a.author_id = ?3)
         ORDER BY a.page_no, a.created_at, a.id
         LIMIT {MAX_DOCUMENT_LIST}"
    ))?;
    let rows = stmt.query_map((document_id, page_no, viewer), from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// An annotation in a device's list, with its document's title.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceAnnotation {
    #[serde(flatten)]
    pub annotation: Annotation,
    /// The document's title (else its file name).
    pub document_title: String,
    /// The document's page count now: an approximate annotation
    /// may sit on a page that re-processing removed.
    pub document_pages: Option<i64>,
}

/// The annotations `viewer` may see in the documents of a device, by
/// document title and page, at most [`MAX_DEVICE_LIST`].
pub fn for_device(conn: &Connection, device_id: i64, viewer: i64) -> Result<Vec<DeviceAnnotation>> {
    let sql = format!(
        "SELECT {COLUMNS},
             coalesce(nullif(trim(d.title), ''), d.original_filename), d.page_count
         FROM annotations a
         JOIN documents d ON d.id = a.document_id
         JOIN device_documents dd ON dd.document_id = a.document_id AND dd.device_id = ?1
         {JOINS}
         WHERE a.private = 0 OR a.author_id = ?2
         ORDER BY 21 COLLATE NOCASE, a.document_id, a.page_no, a.created_at, a.id
         LIMIT {MAX_DEVICE_LIST}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map((device_id, viewer), |r| {
        Ok(DeviceAnnotation {
            annotation: from_row(r)?,
            document_title: r.get(20)?,
            document_pages: r.get(21)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every annotation, private ones included (the export), by document and
/// page.
pub fn all(conn: &Connection) -> Result<Vec<Annotation>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} ORDER BY a.document_id, a.page_no, a.created_at, a.id"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Finds the annotations of a page again after its text was rewritten
/// (`words`: the page's new words). Found ones move to their text and lose
/// the approximate mark; the others keep their position and get it. Notes
/// move with their word. Returns how many were checked. Run it in the
/// transaction that wrote the page.
pub fn reanchor_page(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
    words: &[WordBox],
) -> Result<usize> {
    let mut stmt = conn.prepare_cached(&format!(
        "{SELECT} WHERE a.document_id = ?1 AND a.page_no = ?2"
    ))?;
    let list: Vec<Annotation> = stmt
        .query_map((document_id, page_no), from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for a in &list {
        let (anchor, rects, point, approximate) = relocate(a, words);
        conn.execute(
            "UPDATE annotations SET quote = ?2, prefix = ?3, suffix = ?4, text_pos = ?5,
                 rects = ?6, x = ?7, y = ?8, approximate = ?9
             WHERE id = ?1",
            rusqlite::params![
                a.id,
                anchor.quote,
                anchor.prefix,
                anchor.suffix,
                (!anchor.quote.is_empty()).then_some(anchor.pos),
                serde_json::to_string(&rects)?,
                point.map(|p| p.0),
                point.map(|p| p.1),
                approximate,
            ],
        )?;
    }
    Ok(list.len())
}

/// Where annotation `a` lies on a page with `words`: its new anchor, boxes,
/// point and whether it is only approximate.
#[allow(clippy::type_complexity)]
pub fn relocate(
    a: &Annotation,
    words: &[WordBox],
) -> (TextAnchor, Vec<Rect>, Option<(f64, f64)>, bool) {
    let point = a.x.zip(a.y);
    if a.quote.is_empty() {
        // A note on a page that had no text: nothing to follow.
        return (a.anchor(), a.rects.clone(), point, a.approximate);
    }
    let Some((from, to)) = anchor::resolve(words, &a.anchor()) else {
        return (a.anchor(), a.rects.clone(), point, true);
    };
    let fresh = anchor::anchor_words(words, from, to).unwrap_or_else(|| a.anchor());
    let rects = anchor::rects_for(words, from, to);
    let point = match (point, a.rects.first(), rects.first()) {
        // The note keeps its offset from its word.
        (Some((x, y)), Some(old), Some(new)) => Some((
            (x + f64::from(new.x - old.x)).clamp(0.0, 1.0),
            (y + f64::from(new.y - old.y)).clamp(0.0, 1.0),
        )),
        (p, _, _) => p,
    };
    (fresh, rects, point, false)
}

/// Marks the annotations of pages past `page_count` approximate (a
/// re-extraction found fewer pages; they are kept, not shown in place).
pub fn mark_beyond(conn: &Connection, document_id: i64, page_count: i64) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE annotations SET approximate = 1 WHERE document_id = ?1 AND page_no > ?2",
        (document_id, page_count),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::{self, PageInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::Role;

    fn words(text: &str, y: f32) -> Vec<WordBox> {
        let mut x = 0.05;
        text.split(' ')
            .map(|t| {
                let w = 0.012 * t.chars().count() as f32;
                let b = WordBox {
                    text: t.into(),
                    x,
                    y,
                    w,
                    h: 0.02,
                };
                x += w + 0.01;
                b
            })
            .collect()
    }

    fn page(conn: &Connection, doc: i64, n: i64, lines: &[&str], ocr: bool) {
        let w: Vec<WordBox> = lines
            .iter()
            .enumerate()
            .flat_map(|(i, l)| words(l, 0.1 + 0.05 * i as f32))
            .collect();
        pages::upsert(
            conn,
            doc,
            &PageInput {
                page_no: n,
                text: lines.join("\n"),
                words: w,
                ocr,
                ..Default::default()
            },
        )
        .unwrap();
    }

    fn setup() -> (Connection, i64, i64, i64) {
        let conn = crate::open_in_memory().unwrap();
        let anna = crate::users::create(&conn, "anna", Some("Anna"), "x", Role::Editor).unwrap();
        let ben = crate::users::create(&conn, "ben", None, "x", Role::Editor).unwrap();
        let (doc, _) = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: HOME,
                sha256: "c".repeat(64),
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
        page(
            &conn,
            doc.id,
            1,
            &["Error E24 means the drain is blocked.", "Clean the filter."],
            false,
        );
        (conn, doc.id, anna.id, ben.id)
    }

    fn highlight(from: usize, to: usize) -> NewAnnotation {
        NewAnnotation {
            kind: Kind::Highlight,
            page_no: 1,
            from: Some(from),
            to: Some(to),
            quote: None,
            x: None,
            y: None,
            body: String::new(),
            private: false,
        }
    }

    fn note(x: f64, y: f64, body: &str) -> NewAnnotation {
        NewAnnotation {
            kind: Kind::Note,
            page_no: 1,
            from: None,
            to: None,
            quote: None,
            x: Some(x),
            y: Some(y),
            body: body.into(),
            private: false,
        }
    }

    #[test]
    fn highlights_and_notes_round_trip_with_privacy() {
        let (conn, doc, anna, ben) = setup();
        let h = create(&conn, doc, &highlight(7, 10), anna).unwrap();
        assert_eq!(h.quote, "Clean the filter.");
        assert_eq!(h.rects.len(), 1);
        assert_eq!(h.author.as_deref(), Some("Anna"));
        assert!(!h.approximate);
        let mut private = note(0.9, 0.11, "  Our filter is the\r\nblue one  ");
        private.private = true;
        let n = create(&conn, doc, &private, anna).unwrap();
        assert_eq!(n.body, "Our filter is the\nblue one");
        assert_eq!(n.quote, "blocked.", "anchored to the nearest word");
        assert_eq!((n.x, n.y), (Some(0.9), Some(0.11)));

        assert_eq!(for_page(&conn, doc, Some(1), anna).unwrap().len(), 2);
        let seen_by_ben = for_page(&conn, doc, None, ben).unwrap();
        assert_eq!(seen_by_ben.len(), 1, "a private note is its author's only");
        assert_eq!(seen_by_ben[0].id, h.id);
        assert!(n.visible_to(anna) && !n.visible_to(ben) && h.visible_to(ben));

        let u = update(
            &conn,
            h.id,
            &AnnotationUpdate {
                body: Some("check monthly".into()),
                private: None,
            },
            anna,
        )
        .unwrap();
        assert_eq!(u.body, "check monthly");
        assert_eq!((u.editor_id, u.edited_by.as_deref()), (None, None));
        // Someone else's change is recorded, the author's clears it.
        let change = |text: &str| AnnotationUpdate {
            body: Some(text.into()),
            private: None,
        };
        let u = update(&conn, h.id, &change("check weekly"), ben).unwrap();
        assert_eq!(u.editor_id, Some(ben));
        assert_eq!(u.edited_by.as_deref(), Some("ben"));
        assert_eq!(u.author.as_deref(), Some("Anna"));
        let same = update(&conn, h.id, &change("check weekly"), anna).unwrap();
        assert_eq!(same.editor_id, Some(ben), "no change, no new editor");
        // The author changing only the privacy keeps the editor: the words
        // are still ben's.
        let hide = |private: bool| AnnotationUpdate {
            body: None,
            private: Some(private),
        };
        let u = update(&conn, h.id, &hide(true), anna).unwrap();
        assert!(u.private);
        assert_eq!(u.editor_id, Some(ben), "privacy only keeps the editor");
        let u = update(&conn, h.id, &hide(false), anna).unwrap();
        assert_eq!(u.edited_by.as_deref(), Some("ben"));
        let u = update(&conn, h.id, &change("check daily"), anna).unwrap();
        assert_eq!(u.editor_id, None);
        delete(&conn, h.id).unwrap();
        assert!(matches!(get(&conn, h.id), Err(DbError::NotFound(_))));

        // Deleting the author deletes their private annotations only.
        let shared = create(&conn, doc, &note(0.5, 0.5, "household"), anna).unwrap();
        conn.execute("DELETE FROM users WHERE id = ?1", [anna])
            .unwrap();
        assert!(get(&conn, n.id).is_err());
        assert_eq!(get(&conn, shared.id).unwrap().author_id, None);
        // Deleting the document deletes the rest.
        crate::documents::delete(&conn, doc).unwrap();
        assert_eq!(all(&conn).unwrap().len(), 0);
    }

    #[test]
    fn a_whole_document_list_is_bounded() {
        let (conn, doc, anna, _) = setup();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?3)
             INSERT INTO annotations (document_id, page_no, kind, body, author_id, x, y)
             SELECT ?1, 1, 'note', 'n' || i, ?2, 0.5, 0.5 FROM n",
            (doc, anna, MAX_DOCUMENT_LIST + 5),
        )
        .unwrap();
        let all = for_page(&conn, doc, None, anna).unwrap();
        assert_eq!(all.len(), usize::try_from(MAX_DOCUMENT_LIST).unwrap());
        assert_eq!(all[0].body, "n1", "oldest first");
    }

    #[test]
    fn input_is_checked() {
        let (conn, doc, anna, _) = setup();
        let bad = [
            highlight(3, 3),
            highlight(0, 99),
            NewAnnotation {
                from: None,
                ..highlight(0, 1)
            },
            NewAnnotation {
                quote: Some("something else".into()),
                ..highlight(0, 2)
            },
            NewAnnotation {
                page_no: 4,
                ..highlight(0, 1)
            },
            NewAnnotation {
                page_no: 2,
                ..highlight(0, 1)
            },
            note(1.5, 0.5, "x"),
            note(0.5, 0.5, "  "),
            note(0.5, 0.5, "bell\u{7}"),
            note(0.5, 0.5, "evil \u{202E}gnp.exe"),
            note(0.5, 0.5, &"x".repeat(MAX_BODY_CHARS + 1)),
            NewAnnotation {
                from: Some(0),
                ..note(0.5, 0.5, "x")
            },
        ];
        for (i, b) in bad.iter().enumerate() {
            let err = create(&conn, doc, b, anna).unwrap_err();
            assert!(
                matches!(err, DbError::Invalid(_) | DbError::Conflict(_)),
                "{i}: {err}"
            );
        }
        // A stale quote is a conflict (the page changed meanwhile).
        assert!(matches!(
            create(
                &conn,
                doc,
                &NewAnnotation {
                    quote: Some("something else".into()),
                    ..highlight(0, 2)
                },
                anna
            ),
            Err(DbError::Conflict(_))
        ));
        // The right quote passes, spacing aside.
        create(
            &conn,
            doc,
            &NewAnnotation {
                quote: Some(" Error   E24 ".into()),
                ..highlight(0, 2)
            },
            anna,
        )
        .unwrap();
        // A note on a page without text has no anchor and is never approximate.
        let n = create(
            &conn,
            doc,
            &NewAnnotation {
                page_no: 3,
                ..note(0.2, 0.3, "scan")
            },
            anna,
        )
        .unwrap();
        assert_eq!(n.quote, "");
        assert!(n.rects.is_empty());
        // Per person and page at most MAX_PER_PAGE.
        for _ in 1..MAX_PER_PAGE {
            create(&conn, doc, &note(0.5, 0.5, "n"), anna).unwrap();
        }
        assert!(create(&conn, doc, &note(0.5, 0.5, "n"), anna).is_err());
    }

    /// Re-OCR with changed text and word offsets: anchors follow their
    /// text; a highlight whose words are gone keeps its place, marked
    /// approximate; a note moves with its word.
    #[test]
    fn annotations_follow_their_text_when_the_page_is_re_ocred() {
        let (conn, doc, anna, _) = setup();
        let h = create(&conn, doc, &highlight(7, 10), anna).unwrap(); // Clean the filter.
        let gone = create(&conn, doc, &highlight(2, 3), anna).unwrap(); // means
        let n = create(&conn, doc, &note(0.14, 0.165, "this one"), anna).unwrap();
        assert_eq!(n.quote, "the", "next to 'the' of 'Clean the filter.'");
        let old_rect = n.rects[0];

        page(
            &conn,
            doc,
            1,
            &[
                "Troubleshooting",
                "Error E 24 : drain blocked.",
                "Please CLEAN THE fil ter.",
            ],
            true,
        );
        let h2 = get(&conn, h.id).unwrap();
        assert!(!h2.approximate);
        assert_eq!(h2.quote, "CLEAN THE fil ter.");
        assert!((h2.rects[0].y - 0.2).abs() < 1e-4, "{:?}", h2.rects);
        let g2 = get(&conn, gone.id).unwrap();
        assert!(g2.approximate, "'means' is gone");
        assert_eq!(g2.rects, gone.rects, "keeps its old position");
        let n2 = get(&conn, n.id).unwrap();
        assert!(!n2.approximate);
        let moved = n2.rects[0];
        assert!((n2.x.unwrap() - (0.14 + f64::from(moved.x - old_rect.x))).abs() < 1e-5);
        assert!((n2.y.unwrap() - (0.165 + f64::from(moved.y - old_rect.y))).abs() < 1e-5);

        // The text comes back with another OCR run: no longer approximate.
        page(
            &conn,
            doc,
            1,
            &["Error E24 means the drain is blocked.", "Clean the filter."],
            false,
        );
        assert!(!get(&conn, gone.id).unwrap().approximate);
        // Fewer pages after a re-extraction: kept, marked approximate.
        assert_eq!(mark_beyond(&conn, doc, 0).unwrap(), 3);
    }
}
