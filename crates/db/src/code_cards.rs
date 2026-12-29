//! Error-code cards: code, meaning, remedy and the manual page that
//! explains them, per device.
//!
//! Extracted cards are suggestions from a document page's error-code table
//! (`origin = extracted`, no device): they show on every device the document
//! is linked to. Users confirm, edit or hide them, and add their own cards to
//! a device (`origin = user`). Re-processing a page replaces only its
//! untouched suggestions ([`set_extracted`]); confirmed, hidden and edited
//! cards survive. See `migrations/0006_code_cards.sql`.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found, required};

/// Longest code in characters.
pub const MAX_CODE_CHARS: usize = 32;
/// Longest meaning in characters.
pub const MAX_MEANING_CHARS: usize = 500;
/// Longest remedy in characters.
pub const MAX_REMEDY_CHARS: usize = 2000;
/// Most user cards per device.
pub const MAX_CARDS_PER_DEVICE: i64 = 1000;
/// Most extracted cards kept per page (hostile input).
pub const MAX_EXTRACTED_PER_PAGE: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStatus {
    Suggested,
    Confirmed,
    Hidden,
}

impl CardStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            CardStatus::Suggested => "suggested",
            CardStatus::Confirmed => "confirmed",
            CardStatus::Hidden => "hidden",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "confirmed" => CardStatus::Confirmed,
            "hidden" => CardStatus::Hidden,
            _ => CardStatus::Suggested,
        }
    }

    /// Display order: confirmed cards first.
    pub const fn rank(self) -> u8 {
        match self {
            CardStatus::Confirmed => 0,
            CardStatus::Suggested => 1,
            CardStatus::Hidden => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardOrigin {
    Extracted,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: i64,
    /// The device of a user card; `None` for an extracted card (it belongs to
    /// its document page and shows on every device the document is linked to).
    pub device_id: Option<i64>,
    pub document_id: Option<i64>,
    /// 1-based
    pub page_no: Option<i64>,
    /// As printed or typed.
    pub code: String,
    /// `manualhive_core::card_code_key(code)`.
    pub code_key: String,
    pub meaning: String,
    pub remedy: String,
    pub status: CardStatus,
    pub origin: CardOrigin,
    pub user_edited: bool,
    /// Language of the card's page (ISO 639-1), when known.
    pub lang: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A card found on a page by the extractor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedCard {
    pub code: String,
    pub meaning: String,
    pub remedy: String,
}

/// A new user card.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardInput {
    pub code: String,
    #[serde(default)]
    pub meaning: String,
    #[serde(default)]
    pub remedy: String,
    #[serde(default)]
    pub document_id: Option<i64>,
    #[serde(default)]
    pub page_no: Option<i64>,
}

/// Changes to a card (absent fields stay; `document_id`/`page_no` set to
/// `null` remove a user card's page link).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CardUpdate {
    pub code: Option<String>,
    pub meaning: Option<String>,
    pub remedy: Option<String>,
    pub status: Option<CardStatus>,
    #[serde(deserialize_with = "double")]
    pub document_id: Option<Option<i64>>,
    #[serde(deserialize_with = "double")]
    pub page_no: Option<Option<i64>>,
}

/// A present field (even `null`) is `Some(..)`; an absent one stays `None`.
fn double<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

const COLS: &str = "c.id, c.device_id, c.document_id, c.page_no, c.code, c.code_key, c.meaning, \
     c.remedy, c.status, c.origin, c.user_edited, p.lang, c.created_at, c.updated_at";
const FROM: &str = "code_cards c LEFT JOIN pages p \
     ON p.document_id = c.document_id AND p.page_no = c.page_no";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Card> {
    let origin: String = r.get(9)?;
    Ok(Card {
        id: r.get(0)?,
        device_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        code: r.get(4)?,
        code_key: r.get(5)?,
        meaning: r.get(6)?,
        remedy: r.get(7)?,
        status: CardStatus::parse(&r.get::<_, String>(8)?),
        origin: if origin == "user" {
            CardOrigin::User
        } else {
            CardOrigin::Extracted
        },
        user_edited: r.get(10)?,
        lang: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

/// Natural order of code keys: prefix, then number (`E2` < `E15` < `E24`).
pub fn key_order(key: &str) -> (String, u64, String) {
    let split = key.find(|c: char| c.is_ascii_digit()).unwrap_or(key.len());
    let (prefix, rest) = key.split_at(split);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let number = if digits.is_empty() {
        0
    } else {
        digits.parse().unwrap_or(u64::MAX)
    };
    (prefix.to_owned(), number, key.to_owned())
}

fn sort_cards(cards: &mut [Card]) {
    cards.sort_by(|a, b| {
        (
            a.status.rank(),
            key_order(&a.code_key),
            a.document_id,
            a.page_no,
            a.id,
        )
            .cmp(&(
                b.status.rank(),
                key_order(&b.code_key),
                b.document_id,
                b.page_no,
                b.id,
            ))
    });
}

fn bounded(value: &str, field: &str, max: usize) -> Result<String> {
    let v = value.trim();
    if v.chars().count() > max {
        return Err(DbError::Invalid(format!(
            "the {field} is too long (at most {max} characters)"
        )));
    }
    if v.chars().any(|c| c.is_control() && c != '\n') {
        return Err(DbError::Invalid(format!(
            "the {field} must not contain control characters"
        )));
    }
    Ok(v.to_owned())
}

/// Validates a code; returns it trimmed with its key.
fn code(value: &str) -> Result<(String, String)> {
    let c = required(value, "code")?;
    if c.chars().count() > MAX_CODE_CHARS {
        return Err(DbError::Invalid(format!(
            "the code is too long (at most {MAX_CODE_CHARS} characters)"
        )));
    }
    if c.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "the code must not contain control characters".into(),
        ));
    }
    let key = manualhive_core::card_code_key(&c);
    if key.is_empty() {
        return Err(DbError::Invalid(
            "the code must contain letters or digits".into(),
        ));
    }
    Ok((c, key))
}

/// Checks a user card's page link: a page needs a document, which must be
/// linked to the device, and the page must exist (when the count is known).
fn check_link(
    conn: &Connection,
    device_id: i64,
    document_id: Option<i64>,
    page_no: Option<i64>,
) -> Result<()> {
    if page_no.is_some() && document_id.is_none() {
        return Err(DbError::Invalid("a page needs a document_id".into()));
    }
    let Some(doc_id) = document_id else {
        return Ok(());
    };
    let linked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM device_documents WHERE device_id = ?1 AND document_id = ?2)",
        (device_id, doc_id),
        |r| r.get(0),
    )?;
    if !linked {
        return Err(DbError::Invalid(
            "the document is not linked to this device".into(),
        ));
    }
    if let Some(p) = page_no {
        if p < 1 {
            return Err(DbError::Invalid("page_no must be >= 1".into()));
        }
        let doc = crate::documents::get(conn, doc_id)?;
        if let Some(count) = doc.page_count
            && p > count
        {
            return Err(DbError::Invalid(format!(
                "page {p} does not exist (the document has {count} pages)"
            )));
        }
    }
    Ok(())
}

pub fn get(conn: &Connection, id: i64) -> Result<Card> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM {FROM} WHERE c.id = ?1"),
            [id],
            from_row,
        ),
        "code card",
    )
}

/// Replaces the extracted suggestions of one page: untouched suggestions
/// (status `suggested`, never edited) are removed, then `cards` are added
/// unless the page already has a card with the same identity (a confirmed,
/// hidden or edited one, which is kept as it is), or the document has a
/// visible card for the code that an editor accepted from an AI suggestion
/// (`source_key` `ai:<id>`).
///
/// A card's identity is its extracted key plus its ordinal among the cards
/// of that key on the page (`source_ord`: 0, 1, … in extraction order), so a
/// code listed twice on one page (the EN and the DE row of a multilingual
/// table) keeps both cards.
pub fn set_extracted(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
    cards: &[ExtractedCard],
) -> Result<()> {
    conn.execute(
        "DELETE FROM code_cards WHERE document_id = ?1 AND page_no = ?2
            AND origin = 'extracted' AND status = 'suggested' AND user_edited = 0",
        (document_id, page_no),
    )?;
    let mut stmt = conn.prepare(
        "INSERT INTO code_cards
             (document_id, page_no, code, code_key, meaning, remedy, origin, source_key,
              source_ord, source_code)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'extracted', ?4, ?7, ?3)
         ON CONFLICT DO NOTHING",
    )?;
    // A kept card that lost its page when the document got shorter
    // ([`truncate_extracted`]) is re-attached when the page comes back with
    // the same code at the same position, instead of a fresh suggestion
    // appearing next to it. Its old page wins; orphans from before
    // `lost_page_no` existed match any page.
    let mut reattach = conn.prepare(&format!(
        "UPDATE code_cards SET page_no = ?2, lost_page_no = NULL, updated_at = {NOW_MS}
          WHERE id = (SELECT id FROM code_cards
                       WHERE document_id = ?1 AND page_no IS NULL AND origin = 'extracted'
                         AND source_key = ?3 AND source_ord = ?4
                         AND (lost_page_no = ?2 OR lost_page_no IS NULL)
                       ORDER BY lost_page_no IS NULL, id LIMIT 1)
            AND NOT EXISTS (SELECT 1 FROM code_cards
                             WHERE document_id = ?1 AND page_no = ?2 AND origin = 'extracted'
                               AND source_key = ?3 AND source_ord = ?4)"
    ))?;
    let mut accepted_ai = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM code_cards WHERE document_id = ?1 AND code_key = ?2
                           AND status <> 'hidden' AND source_key LIKE 'ai:%')",
    )?;
    let mut kept_part = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM code_cards WHERE document_id = ?1 AND page_no = ?2
                           AND origin = 'extracted' AND source_key = ?3
                           AND (status <> 'suggested' OR user_edited = 1))",
    )?;
    let mut seen: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for c in cards.iter().take(MAX_EXTRACTED_PER_PAGE) {
        let key = manualhive_core::card_code_key(&c.code);
        if key.is_empty() || c.code.trim().is_empty() {
            continue;
        }
        // A row that the earlier rules read as its first code only (a kept
        // `F05` card) and that now reads as a two-part code (`F05 E01`): the
        // kept card stands for the row, no second suggestion next to it.
        if let Some([first, _]) = manualhive_core::two_part_code_parts(&c.code)
            && kept_part.query_row((document_id, page_no, &first), |r| r.get::<_, bool>(0))?
        {
            continue;
        }
        let ord = seen.entry(key.clone()).or_insert(0);
        let this_ord = *ord;
        *ord += 1;
        if reattach.execute((document_id, page_no, &key, this_ord))? > 0 {
            continue;
        }
        // A card an editor accepted from an AI suggestion stands for
        // its code in this document: no rule suggestion is added next to it.
        if accepted_ai.query_row((document_id, &key), |r| r.get::<_, bool>(0))? {
            continue;
        }
        let clip = |s: &str, max: usize| s.trim().chars().take(max).collect::<String>();
        stmt.execute((
            document_id,
            page_no,
            clip(&c.code, MAX_CODE_CHARS),
            &key,
            clip(&c.meaning, MAX_MEANING_CHARS),
            clip(&c.remedy, MAX_REMEDY_CHARS),
            this_ord,
        ))?;
    }
    Ok(())
}

/// Recomputes every card's key under the current code rules
/// ([`manualhive_core::card_code_key`]; run when
/// `manualhive_core::CODE_RULES_VERSION` changes), so a card typed
/// `F05-E01` is found as `F5E1` after the two-part rule came in and a `dB`
/// row is no longer keyed `D8`. An extracted card's identity (`source_key`)
/// follows: from its code while it is unedited or its code was not changed
/// by hand (its old key is its old identity), else from the code text it was
/// found as (`source_code`, migration 41), so re-extraction under the new
/// rules finds it again and adds no second suggestion of that code. A card
/// whose code was changed by hand before migration 41 has no found-as text:
/// its identity is recomputed from its old identity, which differs from the
/// key of the text it was found as when the new rules read that text
/// differently than its old key (the remaining case; then one suggestion of
/// the found code can appear next to it). Cards accepted from the AI
/// (`ai:<id>`) keep theirs. A recomputed identity
/// that another card of the page already has is left as it was. Returns
/// the number of cards changed.
pub fn rekey(conn: &Connection) -> Result<usize> {
    type Row = (i64, String, String, Option<String>, bool, Option<String>);
    let rows: Vec<Row> = {
        let mut stmt = conn.prepare(
            "SELECT id, code, code_key, source_key, user_edited, source_code
               FROM code_cards ORDER BY id",
        )?;
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut update = conn
        .prepare("UPDATE OR IGNORE code_cards SET code_key = ?2, source_key = ?3 WHERE id = ?1")?;
    let mut keep_source = conn.prepare("UPDATE code_cards SET code_key = ?2 WHERE id = ?1")?;
    let mut n = 0;
    for (id, code, old_key, source, edited, found_as) in rows {
        let key = manualhive_core::card_code_key(&code);
        if key.is_empty() {
            continue;
        }
        let new_source = match source.as_deref() {
            None => None,
            Some(s) if s.starts_with("ai:") => Some(s.to_owned()),
            Some(_) if !edited => Some(key.clone()),
            // Edited, but its code still has the key it was found under
            // (only meaning, remedy or status changed): the identity follows
            // the code, as for an unedited card.
            Some(s) if s == old_key => Some(key.clone()),
            // Its code was changed by hand: the identity stays the code it
            // was found as, read under the current rules; without the
            // found-as text (changed before migration 41), its old identity.
            Some(s) => Some(
                found_as
                    .as_deref()
                    .map(manualhive_core::card_code_key)
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| manualhive_core::card_code_key(s)),
            ),
        };
        if key == old_key && new_source == source {
            continue;
        }
        if update.execute((id, &key, &new_source))? == 0 {
            // Its new identity is taken on the page: keep the old one.
            keep_source.execute((id, &key))?;
        }
        n += 1;
    }
    Ok(n)
}

/// The document got shorter on re-processing: cards of the pages after
/// `page_count` that the user did not keep (untouched suggestions, and
/// hidden cards never edited) are removed; confirmed and edited cards keep
/// their text but lose their page (`page_no` NULL), which no longer exists.
/// Returns the number of cards removed.
pub fn truncate_extracted(conn: &Connection, document_id: i64, page_count: i64) -> Result<usize> {
    let removed = conn.execute(
        "DELETE FROM code_cards WHERE document_id = ?1 AND page_no > ?2
            AND origin = 'extracted' AND status <> 'confirmed' AND user_edited = 0",
        (document_id, page_count),
    )?;
    conn.execute(
        &format!(
            "UPDATE code_cards SET lost_page_no = page_no, page_no = NULL, updated_at = {NOW_MS}
              WHERE document_id = ?1 AND page_no > ?2 AND origin = 'extracted'"
        ),
        (document_id, page_count),
    )?;
    Ok(removed)
}

/// A device's cards (its own and the extracted cards of its documents),
/// hidden ones included: confirmed first, then by code.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Card>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM {FROM}
         WHERE c.device_id = ?1
            OR (c.origin = 'extracted' AND c.document_id IN
                (SELECT document_id FROM device_documents WHERE device_id = ?1))"
    ))?;
    let rows = stmt.query_map([device_id], from_row)?;
    let mut cards: Vec<Card> = rows.collect::<rusqlite::Result<_>>()?;
    sort_cards(&mut cards);
    Ok(cards)
}

/// The extracted cards of a document, by page.
pub fn for_document(conn: &Connection, document_id: i64) -> Result<Vec<Card>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM {FROM} WHERE c.document_id = ?1 AND c.origin = 'extracted'
         ORDER BY c.page_no, c.id"
    ))?;
    let rows = stmt.query_map([document_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Visible (not hidden) cards with a code key, each with the device it shows
/// on: user cards once, extracted cards once per device their document is
/// linked to (extracted cards of unlinked documents are left out).
pub fn visible_by_key(conn: &Connection, key: &str) -> Result<Vec<(i64, Card)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT dev, {COLS} FROM (
             SELECT id AS cid, device_id AS dev FROM code_cards
              WHERE code_key = ?1 AND status <> 'hidden' AND origin = 'user'
             UNION ALL
             SELECT cc.id, dd.device_id FROM code_cards cc
               JOIN device_documents dd ON dd.document_id = cc.document_id
              WHERE cc.code_key = ?1 AND cc.status <> 'hidden' AND cc.origin = 'extracted'
         ) x JOIN code_cards c ON c.id = x.cid
         LEFT JOIN pages p ON p.document_id = c.document_id AND p.page_no = c.page_no"
    ))?;
    let rows = stmt.query_map([key], |r| {
        let dev: i64 = r.get(0)?;
        // Columns of the card follow the device id.
        let card = Card {
            id: r.get(1)?,
            device_id: r.get(2)?,
            document_id: r.get(3)?,
            page_no: r.get(4)?,
            code: r.get(5)?,
            code_key: r.get(6)?,
            meaning: r.get(7)?,
            remedy: r.get(8)?,
            status: CardStatus::parse(&r.get::<_, String>(9)?),
            origin: if r.get::<_, String>(10)? == "user" {
                CardOrigin::User
            } else {
                CardOrigin::Extracted
            },
            user_edited: r.get(11)?,
            lang: r.get(12)?,
            created_at: r.get(13)?,
            updated_at: r.get(14)?,
        };
        Ok((dev, card))
    })?;
    let mut out: Vec<(i64, Card)> = rows.collect::<rusqlite::Result<_>>()?;
    out.sort_by(|a, b| {
        (a.0, a.1.status.rank(), a.1.document_id, a.1.page_no, a.1.id).cmp(&(
            b.0,
            b.1.status.rank(),
            b.1.document_id,
            b.1.page_no,
            b.1.id,
        ))
    });
    Ok(out)
}

/// A page whose text carries a code (from the `codes` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodePage {
    pub document_id: i64,
    pub page_no: i64,
    /// The code as printed on the page.
    pub raw: String,
    pub lang: Option<String>,
}

/// Pages carrying a code key, by document and page (first printed form).
pub fn pages_with_key(conn: &Connection, key: &str) -> Result<Vec<CodePage>> {
    let mut stmt = conn.prepare(
        "SELECT p.document_id, p.page_no, min(c.raw), p.lang FROM codes c
         JOIN pages p ON p.id = c.page_id
         WHERE c.normalized = ?1
         GROUP BY p.document_id, p.page_no
         ORDER BY p.document_id, p.page_no
         LIMIT 500",
    )?;
    let rows = stmt.query_map([key], |r| {
        Ok(CodePage {
            document_id: r.get(0)?,
            page_no: r.get(1)?,
            raw: r.get(2)?,
            lang: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Adds a confirmed user card to a device.
pub fn create(conn: &Connection, device_id: i64, input: &CardInput) -> Result<Card> {
    crate::devices::get(conn, device_id)?;
    let (code, key) = code(&input.code)?;
    let meaning = bounded(&input.meaning, "meaning", MAX_MEANING_CHARS)?;
    let remedy = bounded(&input.remedy, "remedy", MAX_REMEDY_CHARS)?;
    check_link(conn, device_id, input.document_id, input.page_no)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM code_cards WHERE device_id = ?1",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_CARDS_PER_DEVICE {
        return Err(DbError::Invalid(format!(
            "a device can have at most {MAX_CARDS_PER_DEVICE} own code cards"
        )));
    }
    conn.execute(
        "INSERT INTO code_cards (device_id, document_id, page_no, code, code_key, meaning,
             remedy, status, origin, user_edited)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'confirmed', 'user', 1)",
        (
            device_id,
            input.document_id,
            input.page_no,
            &code,
            &key,
            &meaning,
            &remedy,
        ),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// A card an editor accepted from an AI suggestion: it belongs to
/// its document page like an extracted card (shown on every device the
/// document is linked to) but is confirmed and counts as edited, so
/// re-processing never replaces it. `source_key` names the suggestion
/// (`ai:<id>`). `Conflict` when the document already has a card for the
/// code that is not hidden (an existing card is never overwritten).
pub fn create_accepted(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
    code_text: &str,
    meaning: &str,
    remedy: &str,
    source_key: &str,
) -> Result<Card> {
    let (code_text, key) = code(code_text)?;
    let meaning = bounded(meaning, "meaning", MAX_MEANING_CHARS)?;
    let remedy = bounded(remedy, "remedy", MAX_REMEDY_CHARS)?;
    let taken: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM code_cards WHERE document_id = ?1 AND code_key = ?2
                           AND status <> 'hidden')",
        (document_id, &key),
        |r| r.get(0),
    )?;
    if taken {
        return Err(DbError::Conflict(format!(
            "this manual already has a card for {code_text}"
        )));
    }
    conn.execute(
        "INSERT INTO code_cards (document_id, page_no, code, code_key, meaning, remedy, status,
             origin, source_key, source_ord, user_edited)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'confirmed', 'extracted', ?7, 0, 1)",
        (
            document_id,
            page_no,
            &code_text,
            &key,
            &meaning,
            &remedy,
            source_key,
        ),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Whether `card` is an untouched rule suggestion: found in a manual by the
/// rules, never confirmed, hidden or edited (cards accepted from the AI
/// are confirmed and count as edited).
pub fn is_untouched_suggestion(card: &Card) -> bool {
    card.origin == CardOrigin::Extracted
        && card.status == CardStatus::Suggested
        && !card.user_edited
}

/// An editor accepted an AI suggestion in place of the rules' card
/// `replaced` for the same code (the rules mis-read the row): `replaced`
/// is superseded, i.e. hidden (re-processing keeps hidden cards and never
/// adds the code again next to an accepted AI card, see
/// [`set_extracted`]), and the accepted card is created
/// ([`create_accepted`]). `Conflict` unless `replaced` is still an
/// untouched suggestion of the document and the document's only visible
/// card for the code.
#[allow(clippy::too_many_arguments)]
pub fn replace_with_accepted(
    conn: &Connection,
    replaced: i64,
    document_id: i64,
    page_no: i64,
    code_text: &str,
    meaning: &str,
    remedy: &str,
    source_key: &str,
) -> Result<Card> {
    let (_, key) = code(code_text)?;
    // A card that is gone (the manual was processed again meanwhile) is a
    // change, not a wrong request.
    let old = match get(conn, replaced) {
        Err(DbError::NotFound(_)) => {
            return Err(DbError::Conflict(
                "the card to replace is gone (the manual was processed again); reload".into(),
            ));
        }
        r => r?,
    };
    if old.document_id != Some(document_id) || old.code_key != key {
        return Err(DbError::Invalid(
            "the card to replace is not this manual's card for the code".into(),
        ));
    }
    let others: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM code_cards WHERE document_id = ?1 AND code_key = ?2
                           AND status <> 'hidden' AND id <> ?3)",
        (document_id, &key, replaced),
        |r| r.get(0),
    )?;
    if !is_untouched_suggestion(&old) || others {
        return Err(DbError::Conflict(
            "the card to replace changed meanwhile, or the manual has another card for the code"
                .into(),
        ));
    }
    conn.execute(
        &format!("UPDATE code_cards SET status = 'hidden', updated_at = {NOW_MS} WHERE id = ?1"),
        [replaced],
    )?;
    create_accepted(
        conn,
        document_id,
        page_no,
        code_text,
        meaning,
        remedy,
        source_key,
    )
}

/// Edits, confirms, hides or restores a card. Changing the code, meaning,
/// remedy or page marks it user-edited (re-processing keeps it as it is);
/// an extracted card keeps its page.
pub fn update(conn: &Connection, id: i64, u: &CardUpdate) -> Result<Card> {
    let card = get(conn, id)?;
    let mut edited = card.user_edited;
    let (code, key) = match &u.code {
        Some(c) => {
            let (c, k) = code(c)?;
            edited |= c != card.code;
            (c, k)
        }
        None => (card.code.clone(), card.code_key.clone()),
    };
    let mut text = |value: &Option<String>, old: &str, field: &str, max: usize| match value {
        Some(v) => {
            let v = bounded(v, field, max)?;
            edited |= v != old;
            Ok::<_, DbError>(v)
        }
        None => Ok(old.to_owned()),
    };
    let meaning = text(&u.meaning, &card.meaning, "meaning", MAX_MEANING_CHARS)?;
    let remedy = text(&u.remedy, &card.remedy, "remedy", MAX_REMEDY_CHARS)?;
    let (mut document_id, mut page_no) = (card.document_id, card.page_no);
    if u.document_id.is_some() || u.page_no.is_some() {
        match (card.origin, card.device_id) {
            (CardOrigin::User, Some(dev)) => {
                if let Some(d) = u.document_id {
                    document_id = d;
                    if d.is_none() {
                        page_no = None;
                    }
                }
                if let Some(p) = u.page_no {
                    page_no = p;
                }
                check_link(conn, dev, document_id, page_no)?;
                edited = true;
            }
            _ => {
                return Err(DbError::Invalid(
                    "the page of a card found in a manual cannot be changed".into(),
                ));
            }
        }
    }
    let status = u.status.unwrap_or(card.status);
    // Restoring a rule card an accepted AI card replaced would show
    // the code twice: refused while that AI card is visible.
    if card.status == CardStatus::Hidden && status != CardStatus::Hidden {
        let (source, doc): (Option<String>, Option<i64>) = conn.query_row(
            "SELECT source_key, document_id FROM code_cards WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let is_ai = source.as_deref().is_some_and(|s| s.starts_with("ai:"));
        if !is_ai && let Some(doc) = doc {
            let replaced: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM code_cards WHERE document_id = ?1
                     AND code_key = ?2 AND status <> 'hidden' AND source_key LIKE 'ai:%')",
                (doc, &key),
                |r| r.get(0),
            )?;
            if replaced {
                return Err(DbError::Conflict(
                    "An accepted AI card replaced this card. Hide that AI card first to restore this one."
                        .into(),
                ));
            }
        }
    }
    conn.execute(
        &format!(
            "UPDATE code_cards SET code = ?2, code_key = ?3, meaning = ?4, remedy = ?5,
                 status = ?6, user_edited = ?7, document_id = ?8, page_no = ?9,
                 updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        (
            id,
            &code,
            &key,
            &meaning,
            &remedy,
            status.as_str(),
            edited,
            document_id,
            page_no,
        ),
    )?;
    get(conn, id)
}

/// Deletes a user card. Cards found in a manual are hidden instead (deleted,
/// they would come back when the document is processed again).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    let card = get(conn, id)?;
    if card.origin == CardOrigin::Extracted {
        return Err(DbError::Conflict(
            "cards found in a manual cannot be deleted; hide them instead".into(),
        ));
    }
    affected(
        conn.execute("DELETE FROM code_cards WHERE id = ?1", [id])?,
        "code card",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents;
    use crate::{devices, open_in_memory};

    fn setup() -> (Connection, i64, i64) {
        let conn = open_in_memory().unwrap();
        let dev = devices::create(
            &conn,
            1,
            &devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let (doc, _) =
            documents::insert_or_get(&conn, &crate::documents::tests::new_doc('a')).unwrap();
        documents::link(&conn, dev, doc.id).unwrap();
        (conn, dev, doc.id)
    }

    fn ex(code: &str, meaning: &str) -> ExtractedCard {
        ExtractedCard {
            code: code.into(),
            meaning: meaning.into(),
            remedy: String::new(),
        }
    }

    /// A card whose code was changed by hand keeps the identity
    /// of the code text it was found as when the rules change (not of its
    /// old key), so re-extraction under the new rules adds no second
    /// suggestion of that code. Without the found-as text (cards changed
    /// before migration 41) the identity comes from the old key: the
    /// documented remaining case, where one suggestion can appear.
    #[test]
    fn rekey_of_a_recoded_card_uses_the_text_it_was_found_as() {
        let (conn, _dev, doc) = setup();
        let page_cards = |page: i64| -> Vec<(String, String)> {
            for_document(&conn, doc)
                .unwrap()
                .into_iter()
                .filter(|c| c.page_no == Some(page))
                .map(|c| (c.code, c.code_key))
                .collect()
        };
        for page in [1, 2] {
            set_extracted(&conn, doc, page, &[ex("F05 E01", "Door lock")]).unwrap();
            let id = for_document(&conn, doc)
                .unwrap()
                .into_iter()
                .find(|c| c.page_no == Some(page))
                .unwrap()
                .id;
            update(
                &conn,
                id,
                &CardUpdate {
                    code: Some("E987".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            // What earlier rules stored as its identity (a key the current
            // rules no longer give the found text).
            conn.execute(
                "UPDATE code_cards SET source_key = 'Q9Z' WHERE id = ?1",
                [id],
            )
            .unwrap();
        }
        let found_as: Option<String> = conn
            .query_row(
                "SELECT source_code FROM code_cards WHERE page_no = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found_as.as_deref(), Some("F05 E01"));
        // Page 2's card was changed before the found-as text was kept.
        conn.execute(
            "UPDATE code_cards SET source_code = NULL WHERE page_no = 2",
            [],
        )
        .unwrap();

        rekey(&conn).unwrap();
        let identity = |page: i64| -> String {
            conn.query_row(
                "SELECT source_key FROM code_cards WHERE page_no = ?1",
                [page],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(identity(1), "F5E1");
        assert_eq!(identity(2), manualhive_core::card_code_key("Q9Z"));

        for page in [1, 2] {
            set_extracted(&conn, doc, page, &[ex("F05 E01", "Door lock")]).unwrap();
        }
        assert_eq!(page_cards(1), [("E987".to_owned(), "E987".to_owned())]);
        // The remaining case: one suggestion of the found code next to it.
        assert_eq!(page_cards(2).len(), 2);
    }

    /// A rules change recomputes every card's key (a user card
    /// typed `F05-E01` is found as `F5E1`; a `dB` row is not `D8`), and a
    /// row now read as a two-part code adds no suggestion next to the kept
    /// card of its first code.
    #[test]
    fn rekey_follows_the_rules_and_kept_rows_get_no_twin() {
        let (conn, dev, doc) = setup();
        let user = create(
            &conn,
            dev,
            &CardInput {
                code: "F05-E01".into(),
                meaning: "Door".into(),
                remedy: String::new(),
                document_id: None,
                page_no: None,
            },
        )
        .unwrap();
        assert_eq!(user.code_key, "F5E1");
        set_extracted(&conn, doc, 1, &[ex("F05", "Door lock")]).unwrap();
        let f05 = for_document(&conn, doc).unwrap()[0].id;
        update(
            &conn,
            f05,
            &CardUpdate {
                status: Some(CardStatus::Confirmed),
                ..Default::default()
            },
        )
        .unwrap();
        set_extracted(&conn, doc, 2, &[ex("dB", "Too loud")]).unwrap();
        // What the earlier rules stored.
        conn.execute(
            "UPDATE code_cards SET code_key = 'F05E01' WHERE id = ?1",
            [user.id],
        )
        .unwrap();
        conn.execute(
            "UPDATE code_cards SET code_key = 'D8', source_key = 'D8' WHERE code = 'dB'",
            [],
        )
        .unwrap();
        assert!(visible_by_key(&conn, "F5E1").unwrap().is_empty());

        assert_eq!(rekey(&conn).unwrap(), 2);
        assert_eq!(rekey(&conn).unwrap(), 0, "idempotent");
        let found: Vec<i64> = visible_by_key(&conn, "F5E1")
            .unwrap()
            .into_iter()
            .map(|(_, c)| c.id)
            .collect();
        assert_eq!(found, [user.id]);
        // `F05E01` typed as a lookup is the same key.
        assert_eq!(
            manualhive_core::lookup_code_key("F05E01").as_deref(),
            Some("F5E1")
        );
        assert!(visible_by_key(&conn, "D8").unwrap().is_empty());
        assert_eq!(visible_by_key(&conn, "DB").unwrap().len(), 1);

        // The row of the confirmed `F05` now reads `F05 E01`: no twin.
        set_extracted(&conn, doc, 1, &[ex("F05 E01", "Door lock")]).unwrap();
        let page1: Vec<(String, CardStatus)> = for_document(&conn, doc)
            .unwrap()
            .into_iter()
            .filter(|c| c.page_no == Some(1))
            .map(|c| (c.code, c.status))
            .collect();
        assert_eq!(page1, [("F05".to_owned(), CardStatus::Confirmed)]);
        // A page without a kept card for the first part gets the suggestion.
        set_extracted(&conn, doc, 3, &[ex("F05 E01", "Door lock")]).unwrap();
        assert!(
            for_document(&conn, doc)
                .unwrap()
                .iter()
                .any(|c| c.page_no == Some(3) && c.code_key == "F5E1")
        );
    }

    #[test]
    fn accepted_ai_cards_replace_rule_suggestions_for_good() {
        let (conn, dev, doc) = setup();
        set_extracted(&conn, doc, 2, &[ex("E01", "Wrong row"), ex("E05", "Foam")]).unwrap();
        let find = |c: &str| {
            for_device(&conn, dev)
                .unwrap()
                .into_iter()
                .filter(|x| x.code_key == manualhive_core::card_code_key(c))
                .collect::<Vec<_>>()
        };
        let e01 = find("E01").remove(0);
        assert!(is_untouched_suggestion(&e01));
        // The rules' card for another code, or a changed card: refused.
        let e05 = find("E05").remove(0);
        assert!(matches!(
            replace_with_accepted(&conn, e05.id, doc, 2, "E01", "x", "", "ai:1"),
            Err(DbError::Invalid(_))
        ));
        let card = replace_with_accepted(
            &conn,
            e01.id,
            doc,
            2,
            "E01",
            "No water supply",
            "Open the tap",
            "ai:1",
        )
        .unwrap();
        assert_eq!(card.status, CardStatus::Confirmed);
        let e01s = find("E01");
        assert_eq!(e01s.len(), 2);
        assert_eq!(get(&conn, e01.id).unwrap().status, CardStatus::Hidden);
        // Twice: the replaced card is no longer an untouched suggestion.
        assert!(matches!(
            replace_with_accepted(&conn, e01.id, doc, 2, "E01", "x", "", "ai:2"),
            Err(DbError::Conflict(_))
        ));
        // Re-extraction (even with other rules: the row read at another
        // position) does not bring a rule card for E01 back; a code the AI
        // card stands for on another page neither.
        set_extracted(
            &conn,
            doc,
            2,
            &[
                ex("E00", "New"),
                ex("E01", "Wrong row"),
                ex("E01", "Again"),
                ex("E05", "Foam"),
            ],
        )
        .unwrap();
        set_extracted(&conn, doc, 3, &[ex("E01", "Elsewhere")]).unwrap();
        let visible: Vec<String> = find("E01")
            .into_iter()
            .filter(|c| c.status != CardStatus::Hidden)
            .map(|c| c.meaning)
            .collect();
        assert_eq!(visible, ["No water supply"]);
        assert_eq!(find("E00").len(), 1);
        assert_eq!(find("E05").len(), 1);
        // The superseded rule card cannot be restored while the
        // AI card is visible; once that is hidden, it can.
        let restore = CardUpdate {
            status: Some(CardStatus::Suggested),
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, e01.id, &restore),
            Err(DbError::Conflict(_))
        ));
        update(
            &conn,
            card.id,
            &CardUpdate {
                status: Some(CardStatus::Hidden),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            update(&conn, e01.id, &restore).unwrap().status,
            CardStatus::Suggested
        );
        // A card that is gone is a conflict, not a wrong request.
        assert!(matches!(
            replace_with_accepted(&conn, 999_999, doc, 2, "E01", "x", "", "ai:3"),
            Err(DbError::Conflict(_))
        ));
    }

    #[test]
    fn reextraction_keeps_confirmed_hidden_and_edited_cards() {
        let (conn, dev, doc) = setup();
        set_extracted(
            &conn,
            doc,
            3,
            &[ex("E24", "Drain"), ex("E2", "Tap"), ex("E20", "Heater")],
        )
        .unwrap();
        let cards = for_device(&conn, dev).unwrap();
        assert_eq!(
            cards.iter().map(|c| c.code.as_str()).collect::<Vec<_>>(),
            ["E2", "E20", "E24"]
        );
        let by = |c: &str| {
            for_device(&conn, dev)
                .unwrap()
                .into_iter()
                .find(|x| x.code == c)
                .unwrap()
        };
        update(
            &conn,
            by("E2").id,
            &CardUpdate {
                status: Some(CardStatus::Confirmed),
                ..Default::default()
            },
        )
        .unwrap();
        update(
            &conn,
            by("E20").id,
            &CardUpdate {
                status: Some(CardStatus::Hidden),
                ..Default::default()
            },
        )
        .unwrap();
        let edited = update(
            &conn,
            by("E24").id,
            &CardUpdate {
                code: Some("E-24".into()),
                meaning: Some("Drain pump blocked".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(edited.user_edited);
        assert_eq!(edited.code_key, "E24");
        // Processed again: other text now; the user's work stays.
        set_extracted(
            &conn,
            doc,
            3,
            &[
                ex("E24", "x"),
                ex("E2", "y"),
                ex("E20", "z"),
                ex("F5", "new"),
            ],
        )
        .unwrap();
        let cards = for_device(&conn, dev).unwrap();
        let summary: Vec<_> = cards
            .iter()
            .map(|c| (c.code.as_str(), c.meaning.as_str(), c.status))
            .collect();
        assert_eq!(
            summary,
            [
                ("E2", "Tap", CardStatus::Confirmed),
                ("E-24", "Drain pump blocked", CardStatus::Suggested),
                ("F5", "new", CardStatus::Suggested),
                ("E20", "Heater", CardStatus::Hidden),
            ]
        );
        // Extracted cards are hidden, not deleted.
        assert!(matches!(
            delete(&conn, by("F5").id),
            Err(DbError::Conflict(_))
        ));
    }

    #[test]
    fn user_cards_validate_and_survive_their_document() {
        let (conn, dev, doc) = setup();
        let card = create(
            &conn,
            dev,
            &CardInput {
                code: " Err 5 ".into(),
                meaning: "Door open".into(),
                remedy: "Close it".into(),
                document_id: Some(doc),
                page_no: Some(2),
            },
        )
        .unwrap();
        assert_eq!(
            (card.code.as_str(), card.code_key.as_str()),
            ("Err 5", "ERR5")
        );
        assert_eq!(card.status, CardStatus::Confirmed);
        assert!(
            create(
                &conn,
                dev,
                &CardInput {
                    code: "  ".into(),
                    meaning: String::new(),
                    remedy: String::new(),
                    document_id: None,
                    page_no: None,
                }
            )
            .is_err()
        );
        assert!(
            create(
                &conn,
                dev,
                &CardInput {
                    code: "E1".into(),
                    meaning: String::new(),
                    remedy: String::new(),
                    document_id: None,
                    page_no: Some(1),
                }
            )
            .is_err()
        );
        assert_eq!(visible_by_key(&conn, "ERR5").unwrap().len(), 1);
        documents::delete(&conn, doc).unwrap();
        let card = get(&conn, card.id).unwrap();
        assert_eq!((card.document_id, card.page_no), (None, None));
        delete(&conn, card.id).unwrap();
        assert!(for_device(&conn, dev).unwrap().is_empty());
    }

    /// The same code twice on one page (EN and DE rows) keeps both
    /// cards, and re-processing still recognises each of them.
    #[test]
    fn same_code_twice_on_a_page_keeps_both_cards() {
        let (conn, dev, doc) = setup();
        let rows = [
            ex("E24", "Drain blocked"),
            ex("E2", "Tap closed"),
            ex("E24", "Abfluss verstopft"),
        ];
        set_extracted(&conn, doc, 4, &rows).unwrap();
        let meanings = |conn: &Connection| {
            let mut m: Vec<(String, String, CardStatus)> = for_device(conn, dev)
                .unwrap()
                .into_iter()
                .map(|c| (c.code, c.meaning, c.status))
                .collect();
            m.sort_by(|a, b| a.1.cmp(&b.1));
            m
        };
        assert_eq!(meanings(&conn).len(), 3);
        // The user confirms the German row; processing again keeps it once.
        let de = for_device(&conn, dev)
            .unwrap()
            .into_iter()
            .find(|c| c.meaning == "Abfluss verstopft")
            .unwrap();
        update(
            &conn,
            de.id,
            &CardUpdate {
                status: Some(CardStatus::Confirmed),
                ..Default::default()
            },
        )
        .unwrap();
        set_extracted(&conn, doc, 4, &rows).unwrap();
        let m = meanings(&conn);
        assert_eq!(
            m,
            [
                (
                    "E24".into(),
                    "Abfluss verstopft".into(),
                    CardStatus::Confirmed
                ),
                ("E24".into(), "Drain blocked".into(), CardStatus::Suggested),
                ("E2".into(), "Tap closed".into(), CardStatus::Suggested),
            ]
        );
    }

    /// A shorter document drops the untouched cards of vanished
    /// pages and keeps confirmed/edited ones without a page.
    #[test]
    fn shorter_document_orphans_kept_cards() {
        let (conn, dev, doc) = setup();
        set_extracted(&conn, doc, 2, &[ex("E1", "kept page")]).unwrap();
        set_extracted(
            &conn,
            doc,
            5,
            &[
                ex("E2", "confirmed"),
                ex("E3", "edited"),
                ex("E4", "untouched"),
                ex("E5", "hidden"),
            ],
        )
        .unwrap();
        let by = |code: &str| {
            for_device(&conn, dev)
                .unwrap()
                .into_iter()
                .find(|c| c.code == code)
                .unwrap()
        };
        let set = |id, u: CardUpdate| update(&conn, id, &u).unwrap();
        set(
            by("E2").id,
            CardUpdate {
                status: Some(CardStatus::Confirmed),
                ..Default::default()
            },
        );
        set(
            by("E3").id,
            CardUpdate {
                remedy: Some("Call service".into()),
                ..Default::default()
            },
        );
        set(
            by("E5").id,
            CardUpdate {
                status: Some(CardStatus::Hidden),
                ..Default::default()
            },
        );
        assert_eq!(truncate_extracted(&conn, doc, 3).unwrap(), 2);
        let left: Vec<(String, Option<i64>, String)> = for_device(&conn, dev)
            .unwrap()
            .into_iter()
            .map(|c| (c.code, c.page_no, c.remedy))
            .collect();
        assert_eq!(
            left,
            [
                ("E2".into(), None, String::new()),
                ("E1".into(), Some(2), String::new()),
                ("E3".into(), None, "Call service".into()),
            ]
        );
        // The orphans stay through another re-processing of the pages left.
        set_extracted(&conn, doc, 2, &[ex("E1", "kept page")]).unwrap();
        assert_eq!(for_device(&conn, dev).unwrap().len(), 3);
    }

    /// When the shortened document grows back, the orphaned
    /// confirmed/edited cards are re-attached to their page instead of a
    /// fresh suggestion appearing next to them; an orphan goes back to the
    /// page it came from even when another page lists the same code first.
    #[test]
    fn grown_back_document_reattaches_orphans() {
        let (conn, dev, doc) = setup();
        set_extracted(&conn, doc, 2, &[ex("E2", "page two")]).unwrap();
        set_extracted(&conn, doc, 5, &[ex("E2", "confirmed"), ex("E3", "edited")]).unwrap();
        let find = |code: &str, page: Option<i64>| {
            for_device(&conn, dev)
                .unwrap()
                .into_iter()
                .find(|c| c.code == code && c.page_no == page)
        };
        let e2 = find("E2", Some(5)).unwrap().id;
        let e3 = find("E3", Some(5)).unwrap().id;
        update(
            &conn,
            e2,
            &CardUpdate {
                status: Some(CardStatus::Confirmed),
                ..Default::default()
            },
        )
        .unwrap();
        update(
            &conn,
            e3,
            &CardUpdate {
                remedy: Some("Call service".into()),
                ..Default::default()
            },
        )
        .unwrap();
        truncate_extracted(&conn, doc, 3).unwrap();
        assert_eq!(get(&conn, e2).unwrap().page_no, None);

        // Grows back: page 2 (untouched suggestion, E2 too) is processed
        // first, then page 5.
        set_extracted(&conn, doc, 2, &[ex("E2", "page two")]).unwrap();
        set_extracted(&conn, doc, 5, &[ex("E2", "confirmed"), ex("E3", "edited")]).unwrap();
        let cards = for_device(&conn, dev).unwrap();
        assert_eq!(cards.len(), 3, "{cards:?}");
        let e2_card = get(&conn, e2).unwrap();
        assert_eq!(e2_card.page_no, Some(5));
        assert_eq!(e2_card.status, CardStatus::Confirmed);
        let e3_card = get(&conn, e3).unwrap();
        assert_eq!(e3_card.page_no, Some(5));
        assert_eq!(e3_card.remedy, "Call service");
        assert_eq!(find("E2", Some(2)).unwrap().status, CardStatus::Suggested);
        // Processing again changes nothing.
        set_extracted(&conn, doc, 5, &[ex("E2", "confirmed"), ex("E3", "edited")]).unwrap();
        assert_eq!(for_device(&conn, dev).unwrap().len(), 3);

        // An orphan from before its old page was recorded matches any page.
        truncate_extracted(&conn, doc, 3).unwrap();
        conn.execute("UPDATE code_cards SET lost_page_no = NULL", [])
            .unwrap();
        set_extracted(&conn, doc, 7, &[ex("E3", "edited")]).unwrap();
        assert_eq!(get(&conn, e3).unwrap().page_no, Some(7));
        assert_eq!(for_device(&conn, dev).unwrap().len(), 3);
    }

    #[test]
    fn natural_key_order() {
        let mut keys = vec!["E24", "E2", "F5", "E15", "ERR5", "E"];
        keys.sort_by_key(|k| key_order(k));
        assert_eq!(keys, ["E", "E2", "E15", "E24", "ERR5", "F5"]);
    }
}
