//! Recall alerts: the notices the weekly check fetched, the
//! devices they were matched with (suggested, confirmed, dismissed), the
//! Safety Gate weekly reports already read, and the check's settings and
//! state. The fetching runs in the server (`manualhive_server::recall`),
//! the matching rules are `manualhive_core::recall`.

use std::collections::HashSet;

use manualhive_core::recall::{Basis, Confidence, RecallMatch};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{DbError, Json, Result, settings};

/// Settings key of [`RecallSettings`].
pub const SETTINGS_KEY: &str = "recall_settings";
/// Settings key of [`RecallState`].
pub const STATE_KEY: &str = "recall_state";
/// Notices older than this many days are dropped unless a device is
/// matched with them.
pub const KEEP_DAYS: i64 = 5 * 365;
/// Most notices kept (the oldest unmatched ones go first).
pub const MAX_RECALLS: i64 = 20_000;

/// The sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// U.S. Consumer Product Safety Commission (public domain).
    Cpsc,
    /// European Commission – Safety Gate (CC BY 4.0).
    SafetyGate,
}

impl Source {
    pub const ALL: [Source; 2] = [Source::Cpsc, Source::SafetyGate];

    pub const fn as_str(self) -> &'static str {
        match self {
            Source::Cpsc => "cpsc",
            Source::SafetyGate => "safety_gate",
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|x| x.as_str() == s)
    }

    /// The attribution every card shows.
    pub const fn attribution(self) -> &'static str {
        match self {
            Source::Cpsc => "U.S. CPSC",
            Source::SafetyGate => "European Commission \u{2013} Safety Gate",
        }
    }
}

/// Which sources the check reads (the outbound switch `recall` turns the
/// whole check on and off).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecallSettings {
    pub cpsc: bool,
    pub safety_gate: bool,
}

impl Default for RecallSettings {
    fn default() -> Self {
        RecallSettings {
            cpsc: true,
            safety_gate: true,
        }
    }
}

impl RecallSettings {
    pub fn enabled(&self, s: Source) -> bool {
        match s {
            Source::Cpsc => self.cpsc,
            Source::SafetyGate => self.safety_gate,
        }
    }
}

pub fn settings(conn: &Connection) -> Result<RecallSettings> {
    Ok(settings::get(conn, SETTINGS_KEY)?.unwrap_or_default())
}

pub fn set_settings(conn: &Connection, s: &RecallSettings) -> Result<()> {
    settings::set(conn, SETTINGS_KEY, s)
}

/// One source's last runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceState {
    /// ms since epoch.
    pub last_attempt_at: Option<i64>,
    pub last_success_at: Option<i64>,
    /// The error of the last attempt (`None` when it succeeded).
    pub last_error: Option<String>,
    /// Notices read in the last successful run.
    pub last_count: i64,
    /// CPSC: the last day (`YYYY-MM-DD`) fully read.
    pub read_until: Option<String>,
}

/// The check's state (written by the server after each run).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecallState {
    pub cpsc: SourceState,
    pub safety_gate: SourceState,
    pub last_run_at: Option<i64>,
    pub next_run_at: Option<i64>,
}

impl RecallState {
    pub fn source(&self, s: Source) -> &SourceState {
        match s {
            Source::Cpsc => &self.cpsc,
            Source::SafetyGate => &self.safety_gate,
        }
    }

    pub fn source_mut(&mut self, s: Source) -> &mut SourceState {
        match s {
            Source::Cpsc => &mut self.cpsc,
            Source::SafetyGate => &mut self.safety_gate,
        }
    }
}

pub fn state(conn: &Connection) -> Result<RecallState> {
    Ok(settings::get(conn, STATE_KEY)?.unwrap_or_default())
}

pub fn set_state(conn: &Connection, s: &RecallState) -> Result<()> {
    settings::set(conn, STATE_KEY, s)
}

/// A notice to store. Over-long text is cut to the column limits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewRecall {
    pub source_id: String,
    pub recall_date: Option<String>,
    pub title: String,
    pub brand: String,
    pub product: String,
    pub model: String,
    pub details: String,
    pub barcodes: Vec<String>,
    pub hazard: String,
    pub remedy: String,
    pub url: Option<String>,
}

/// At most `max` bytes of `s`, cut at a character boundary.
pub fn cut(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Inserts or updates a notice; returns its id.
pub fn upsert(conn: &Connection, source: Source, r: &NewRecall) -> Result<i64> {
    let source_id = cut(&r.source_id, 100);
    let title = cut(&r.title, 1000);
    if source_id.is_empty() || title.is_empty() {
        return Err(DbError::Invalid("a recall needs an id and a title".into()));
    }
    let date = r
        .recall_date
        .as_deref()
        .filter(|d| manualhive_core::recall::day_number(d).is_some())
        .map(|d| d[..10].to_owned());
    let url = r.url.as_deref().and_then(|u| official_url(source, u));
    let barcodes: Vec<&String> = r.barcodes.iter().take(50).collect();
    let id = conn.query_row(
        "INSERT INTO recalls (source, source_id, recall_date, title, brand, product, model,
                              details, barcodes, hazard, remedy, url)
         VALUES (?1, ?2, date(?3), ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (source, source_id) DO UPDATE SET
             recall_date = excluded.recall_date, title = excluded.title,
             brand = excluded.brand, product = excluded.product, model = excluded.model,
             details = excluded.details, barcodes = excluded.barcodes,
             hazard = excluded.hazard, remedy = excluded.remedy, url = excluded.url,
             fetched_at = excluded.fetched_at
         RETURNING id",
        params![
            source.as_str(),
            source_id,
            date,
            title,
            cut(&r.brand, 2000),
            cut(&r.product, 2000),
            cut(&r.model, 4000),
            cut(&r.details, 8000),
            serde_json::to_string(&barcodes)?,
            cut(&r.hazard, 4000),
            cut(&r.remedy, 4000),
            url,
        ],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// Hosts whose pages may be linked as a source's official notice.
pub const fn official_hosts(source: Source) -> &'static [&'static str] {
    match source {
        Source::Cpsc => &[
            "cpsc.gov",
            "www.cpsc.gov",
            "saferproducts.gov",
            "www.saferproducts.gov",
        ],
        Source::SafetyGate => &["ec.europa.eu"],
    }
}

/// `url` when it is an https link to one of the source's own hosts
/// ([`official_hosts`]: no other port, no user name), else `None`: a card
/// or a notification never shows "Official notice" for another site.
pub fn official_url(source: Source, url: &str) -> Option<String> {
    let url = url.trim();
    if url.len() > 2000 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    (u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && official_hosts(source).contains(&host.as_str()))
    .then(|| u.to_string())
}

/// A stored notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recall {
    pub id: i64,
    pub source: Source,
    pub source_id: String,
    /// "Source: …" attribution.
    pub attribution: &'static str,
    pub recall_date: Option<String>,
    pub title: String,
    pub brand: String,
    pub product: String,
    pub model: String,
    pub details: String,
    pub barcodes: Vec<String>,
    pub hazard: String,
    pub remedy: String,
    pub url: Option<String>,
}

const RECALL_COLS: &str = "r.id, r.source, r.source_id, r.recall_date, r.title, r.brand, \
     r.product, r.model, r.details, r.barcodes, r.hazard, r.remedy, r.url";

fn recall_at(row: &Row<'_>, at: usize) -> rusqlite::Result<Recall> {
    let source: String = row.get(at + 1)?;
    let source = Source::parse(&source).unwrap_or(Source::Cpsc);
    Ok(Recall {
        id: row.get(at)?,
        source,
        source_id: row.get(at + 2)?,
        attribution: source.attribution(),
        recall_date: row.get(at + 3)?,
        title: row.get(at + 4)?,
        brand: row.get(at + 5)?,
        product: row.get(at + 6)?,
        model: row.get(at + 7)?,
        details: row.get(at + 8)?,
        barcodes: row.get::<_, Json<Vec<String>>>(at + 9)?.0,
        hazard: row.get(at + 10)?,
        remedy: row.get(at + 11)?,
        url: row
            .get::<_, Option<String>>(at + 12)?
            .and_then(|u| official_url(source, &u)),
    })
}

/// Calls `f` with every stored notice, one at a time (the check streams
/// them past the devices instead of loading all of them).
pub fn for_each(conn: &Connection, mut f: impl FnMut(&Recall)) -> Result<()> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RECALL_COLS} FROM recalls r ORDER BY r.id"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        f(&recall_at(row, 0)?);
    }
    Ok(())
}

pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM recalls", [], |r| r.get(0))?)
}

/// A device as the matcher needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchDevice {
    pub id: i64,
    pub space_id: i64,
    pub name: String,
    pub brand_key: Option<String>,
    pub brand_aliases: Vec<String>,
    pub model: Option<String>,
    pub purchase_date: Option<String>,
    /// Values of the device's barcode fields (custom fields named like
    /// EAN, GTIN, UPC or barcode).
    pub barcodes: Vec<String>,
}

/// Whether a custom field holds a barcode (by its name): one of its words
/// (digits after it allowed: "EAN13", "GTIN-14") is EAN, GTIN, UPC or
/// barcode, or it has the words "bar code". Whole words only, so
/// "Cleaning" or "Upcoming" are not barcode fields.
pub fn is_barcode_field(name: &str) -> bool {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()))
        .collect();
    words
        .iter()
        .any(|w| matches!(*w, "ean" | "gtin" | "upc" | "barcode" | "barcodes"))
        || words.windows(2).any(|p| p == ["bar", "code"])
}

fn barcode_values(fields: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in fields {
        if !is_barcode_field(k) {
            continue;
        }
        match v {
            Value::String(s) => out.extend(
                s.split([',', ';', '\n'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            ),
            Value::Number(n) => out.push(n.to_string()),
            _ => {}
        }
    }
    out
}

/// Every device that has a brand and a model or a barcode field.
pub fn match_devices(conn: &Connection) -> Result<Vec<MatchDevice>> {
    let mut stmt = conn.prepare(
        "SELECT d.id, d.space_id, d.name, b.normalized, d.model, d.purchase_date,
                d.custom_fields, d.brand_id
           FROM devices d LEFT JOIN brands b ON b.id = d.brand_id
          ORDER BY d.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            MatchDevice {
                id: r.get(0)?,
                space_id: r.get(1)?,
                name: r.get(2)?,
                brand_key: r.get(3)?,
                brand_aliases: Vec::new(),
                model: r.get(4)?,
                purchase_date: r.get(5)?,
                barcodes: barcode_values(&r.get::<_, Json<Map<String, Value>>>(6)?.0),
            },
            r.get::<_, Option<i64>>(7)?,
        ))
    })?;
    let mut alias_stmt = conn.prepare("SELECT alias FROM brand_aliases WHERE brand_id = ?1")?;
    let mut out = Vec::new();
    for row in rows {
        let (mut d, brand_id) = row?;
        if let Some(b) = brand_id {
            d.brand_aliases = alias_stmt
                .query_map([b], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        if (d.brand_key.is_some() && d.model.as_deref().is_some_and(|m| !m.trim().is_empty()))
            || !d.barcodes.is_empty()
        {
            out.push(d);
        }
    }
    Ok(out)
}

/// A match the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub device_id: i64,
    pub recall_id: i64,
    pub found: RecallMatch,
}

/// A new suggestion (for the notification).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSuggestion {
    pub match_id: i64,
    pub device_id: i64,
    pub recall_id: i64,
    pub confidence: Confidence,
}

/// Stores what one full matching pass found: new pairs become
/// suggestions, open suggestions get the current confidence, and open
/// suggestions the pass no longer finds (the device was edited) are
/// removed. Confirmed and dismissed pairs are never touched, so a
/// dismissed recall is never suggested again for that device. Returns the
/// new suggestions. Callers pass a transaction.
pub fn record_matches(tx: &Connection, found: &[Found]) -> Result<Vec<NewSuggestion>> {
    let mut new = Vec::new();
    {
        let mut insert = tx.prepare(
            "INSERT INTO recall_matches (device_id, recall_id, confidence, basis, matched,
                                         purchase_note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (device_id, recall_id) DO NOTHING
             RETURNING id",
        )?;
        let mut refresh = tx.prepare(
            "UPDATE recall_matches SET confidence = ?3, basis = ?4, matched = ?5,
                    purchase_note = ?6
              WHERE device_id = ?1 AND recall_id = ?2 AND status = 'suggested'",
        )?;
        for f in found {
            let p = params![
                f.device_id,
                f.recall_id,
                f.found.confidence.as_str(),
                f.found.basis.as_str(),
                serde_json::to_string(&f.found.matched)?,
                f.found.lowered_by_purchase_date,
            ];
            let id: Option<i64> = insert.query_row(p, |r| r.get(0)).optional()?;
            match id {
                Some(match_id) => new.push(NewSuggestion {
                    match_id,
                    device_id: f.device_id,
                    recall_id: f.recall_id,
                    confidence: f.found.confidence,
                }),
                None => {
                    refresh.execute(p)?;
                }
            }
        }
    }
    let keep: HashSet<(i64, i64)> = found.iter().map(|f| (f.device_id, f.recall_id)).collect();
    let open: Vec<(i64, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, device_id, recall_id FROM recall_matches WHERE status = 'suggested'",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, d, r) in open {
        if !keep.contains(&(d, r)) {
            tx.execute("DELETE FROM recall_matches WHERE id = ?1", [id])?;
        }
    }
    Ok(new)
}

/// A suggestion or confirmed recall, with its notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecallMatchView {
    pub id: i64,
    pub device_id: i64,
    pub device_name: String,
    pub space_id: i64,
    pub status: String,
    pub confidence: Confidence,
    pub basis: Basis,
    pub matched: Vec<String>,
    /// The confidence was lowered: bought more than a year after the
    /// recall date.
    pub purchase_note: bool,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub recall: Recall,
}

const MATCH_SELECT: &str = "SELECT m.id, m.device_id, d.name, d.space_id, m.status, \
     m.confidence, m.basis, m.matched, m.purchase_note, m.created_at, m.decided_at, ";

fn match_view(row: &Row<'_>) -> rusqlite::Result<RecallMatchView> {
    let confidence: String = row.get(5)?;
    let basis: String = row.get(6)?;
    Ok(RecallMatchView {
        id: row.get(0)?,
        device_id: row.get(1)?,
        device_name: row.get(2)?,
        space_id: row.get(3)?,
        status: row.get(4)?,
        confidence: Confidence::parse(&confidence).unwrap_or(Confidence::Possible),
        basis: Basis::parse(&basis).unwrap_or(Basis::Family),
        matched: row.get::<_, Json<Vec<String>>>(7)?.0,
        purchase_note: row.get(8)?,
        created_at: row.get(9)?,
        decided_at: row.get(10)?,
        recall: recall_at(row, 11)?,
    })
}

fn select_matches(
    conn: &Connection,
    filter: &str,
    p: &[&dyn rusqlite::ToSql],
) -> Result<Vec<RecallMatchView>> {
    let sql = format!(
        "{MATCH_SELECT}{RECALL_COLS}
           FROM recall_matches m
           JOIN devices d ON d.id = m.device_id
           JOIN recalls r ON r.id = m.recall_id
          WHERE {filter}
          ORDER BY CASE m.status WHEN 'confirmed' THEN 0 ELSE 1 END,
                   CASE m.confidence WHEN 'strong' THEN 0 WHEN 'likely' THEN 1 ELSE 2 END,
                   r.recall_date DESC, m.id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    Ok(stmt
        .query_map(p, match_view)?
        .collect::<rusqlite::Result<_>>()?)
}

/// A device's confirmed recalls, and its open suggestions when asked.
pub fn of_device(
    conn: &Connection,
    device_id: i64,
    suggestions: bool,
) -> Result<Vec<RecallMatchView>> {
    let statuses = if suggestions {
        "m.status IN ('confirmed', 'suggested')"
    } else {
        "m.status = 'confirmed'"
    };
    select_matches(
        conn,
        &format!("m.device_id = ?1 AND {statuses}"),
        &[&device_id],
    )
}

/// Matches with `status` on devices of `spaces` (an SQL-safe id list).
pub fn list(conn: &Connection, status: &str, spaces: &[i64]) -> Result<Vec<RecallMatchView>> {
    if !matches!(status, "suggested" | "confirmed" | "dismissed") {
        return Err(DbError::Invalid(format!("unknown status {status:?}")));
    }
    select_matches(
        conn,
        &format!(
            "m.status = ?1 AND {}",
            crate::spaces::in_list("d.space_id", spaces)
        ),
        &[&status],
    )
}

pub fn get(conn: &Connection, id: i64) -> Result<RecallMatchView> {
    select_matches(conn, "m.id = ?1", &[&id])?
        .into_iter()
        .next()
        .ok_or(DbError::NotFound("recall match"))
}

/// An editor's decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Confirm,
    Dismiss,
    /// A dismissed match becomes a suggestion again (admins).
    Restore,
}

/// Confirms a suggestion or dismisses a suggestion or confirmed recall
/// (a mistake). A dismissed pair is never suggested again unless it is
/// restored: then it is an open suggestion once more.
pub fn decide(conn: &Connection, id: i64, d: Decision, by: Option<i64>) -> Result<RecallMatchView> {
    let current: String = conn
        .query_row(
            "SELECT status FROM recall_matches WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(DbError::NotFound("recall match"))?;
    let to = match (d, current.as_str()) {
        (Decision::Confirm, "suggested" | "confirmed") => "confirmed",
        (Decision::Dismiss, "suggested" | "confirmed") => "dismissed",
        (Decision::Restore, "dismissed") => "suggested",
        _ => return Err(DbError::NotFound("recall match")),
    };
    conn.execute(
        "UPDATE recall_matches SET status = ?2, decided_at = ?3, decided_by = ?4
          WHERE id = ?1",
        params![id, to, crate::now_ms(), by],
    )?;
    get(conn, id)
}

/// Open suggestions on devices of `spaces`.
pub fn open_count(conn: &Connection, spaces: &[i64]) -> Result<i64> {
    Ok(conn.query_row(
        &format!(
            "SELECT count(*) FROM recall_matches m JOIN devices d ON d.id = m.device_id
              WHERE m.status = 'suggested' AND {}",
            crate::spaces::in_list("d.space_id", spaces)
        ),
        [],
        |r| r.get(0),
    )?)
}

/// Whether documents are being processed (ingest jobs running or due, AI
/// jobs running): the scheduled recall check waits for them, so its
/// memory never adds to theirs.
pub fn heavy_work_pending(conn: &Connection, now_ms: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE state = 'running'
                           OR (state = 'queued' AND run_after <= ?1))
             OR EXISTS (SELECT 1 FROM ai_jobs WHERE state = 'running')",
        [now_ms],
        |r| r.get(0),
    )?)
}

/// A Safety Gate weekly report's state: `None` (never tried), or the
/// state and attempts so far.
pub fn report(conn: &Connection, report_id: &str) -> Result<Option<(String, i64)>> {
    Ok(conn
        .query_row(
            "SELECT state, attempts FROM recall_reports
              WHERE source = 'safety_gate' AND report_id = ?1",
            [report_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Records a weekly report as read (`error` `None`) or as failed once more.
pub fn mark_report(
    conn: &Connection,
    report_id: &str,
    published: Option<&str>,
    error: Option<&str>,
) -> Result<()> {
    let state = if error.is_some() { "failed" } else { "done" };
    conn.execute(
        "INSERT INTO recall_reports (source, report_id, published, state, error)
         VALUES ('safety_gate', ?1, date(?2), ?3, ?4)
         ON CONFLICT (source, report_id) DO UPDATE SET
             state = excluded.state, error = excluded.error,
             attempts = CASE WHEN excluded.state = 'failed' THEN attempts + 1 ELSE attempts END,
             updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)",
        params![report_id, published, state, error.map(|e| cut(e, 500))],
    )?;
    Ok(())
}

/// Drops notices older than [`KEEP_DAYS`] before `today` (`YYYY-MM-DD`)
/// and the oldest beyond [`MAX_RECALLS`], except notices a device is
/// matched with (in any state: a dismissal must outlive a re-download),
/// and report marks older than the kept notices. Returns the notices
/// dropped.
pub fn prune(conn: &Connection, today: &str) -> Result<usize> {
    let unmatched = "NOT EXISTS (SELECT 1 FROM recall_matches m WHERE m.recall_id = recalls.id)";
    let mut n = conn.execute(
        &format!(
            "DELETE FROM recalls
              WHERE coalesce(recall_date, date(fetched_at / 1000, 'unixepoch'))
                    < date(?1, ?2)
                AND {unmatched}"
        ),
        params![today, format!("-{KEEP_DAYS} days")],
    )?;
    let total = count(conn)?;
    if total > MAX_RECALLS {
        n += conn.execute(
            &format!(
                "DELETE FROM recalls WHERE id IN (
                    SELECT id FROM recalls WHERE {unmatched}
                     ORDER BY coalesce(recall_date, '0000-00-00'), id LIMIT ?1)"
            ),
            [total - MAX_RECALLS],
        )?;
    }
    conn.execute(
        "DELETE FROM recall_reports WHERE published < date(?1, ?2)",
        params![today, format!("-{KEEP_DAYS} days")],
    )?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    fn db() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let conn = db.connect().unwrap();
        (dir, conn)
    }

    fn recall(id: &str, date: &str) -> NewRecall {
        NewRecall {
            source_id: id.into(),
            recall_date: Some(date.into()),
            title: format!("Recall {id}"),
            brand: "Acme".into(),
            details: "Model HX2000".into(),
            barcodes: vec!["4006381333931".into()],
            url: Some("https://www.cpsc.gov/Recalls/x".into()),
            ..NewRecall::default()
        }
    }

    fn found(device_id: i64, recall_id: i64, c: Confidence) -> Found {
        Found {
            device_id,
            recall_id,
            found: RecallMatch {
                confidence: c,
                basis: Basis::Model,
                matched: vec!["HX2000".into()],
                lowered_by_purchase_date: false,
            },
        }
    }

    fn device(conn: &Connection, name: &str) -> i64 {
        conn.query_row(
            "INSERT INTO devices (space_id, name, model, custom_fields)
             VALUES ((SELECT id FROM spaces LIMIT 1), ?1, 'HX2000', '{\"EAN\": \"4006381333931\"}')
             RETURNING id",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn upsert_cuts_and_validates() {
        let (_d, conn) = db();
        let mut r = recall("1", "2026-12-17T00:00:00");
        r.title = "é".repeat(600);
        r.url = Some("javascript:alert(1)".into());
        let id = upsert(&conn, Source::Cpsc, &r).unwrap();
        // Same source id: the row is updated, not duplicated.
        let again = upsert(&conn, Source::Cpsc, &r).unwrap();
        assert_eq!(id, again);
        // Another source may use the same id.
        assert_ne!(id, upsert(&conn, Source::SafetyGate, &r).unwrap());
        let mut all = Vec::new();
        for_each(&conn, |r| all.push(r.clone())).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].recall_date.as_deref(), Some("2026-12-17"));
        assert_eq!(all[0].title.len(), 1000);
        assert_eq!(all[0].url, None);
        assert_eq!(all[0].attribution, "U.S. CPSC");
        r.title = String::new();
        assert!(upsert(&conn, Source::Cpsc, &r).is_err());
    }

    #[test]
    fn suggestions_confirm_dismiss_and_never_again() {
        let (_d, conn) = db();
        let r1 = upsert(&conn, Source::Cpsc, &recall("1", "2026-01-01")).unwrap();
        let r2 = upsert(&conn, Source::Cpsc, &recall("2", "2026-02-01")).unwrap();
        let dev = device(&conn, "Heater");
        let devices = match_devices(&conn).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].barcodes, ["4006381333931"]);
        let pass = [
            found(dev, r1, Confidence::Likely),
            found(dev, r2, Confidence::Possible),
        ];
        let new = record_matches(&conn, &pass).unwrap();
        assert_eq!(new.len(), 2);
        // The same pass again: nothing new.
        assert!(record_matches(&conn, &pass).unwrap().is_empty());
        let all = of_device(&conn, dev, true).unwrap();
        assert_eq!(all.len(), 2);
        assert!(of_device(&conn, dev, false).unwrap().is_empty());
        let m1 = new.iter().find(|n| n.recall_id == r1).unwrap().match_id;
        let m2 = new.iter().find(|n| n.recall_id == r2).unwrap().match_id;
        let c = decide(&conn, m1, Decision::Confirm, None).unwrap();
        assert_eq!(c.status, "confirmed");
        decide(&conn, m2, Decision::Dismiss, None).unwrap();
        // Dismissed is final (404 for another decision).
        assert!(decide(&conn, m2, Decision::Confirm, None).is_err());
        // Never suggested again, and a confirmed one stays when the pass
        // no longer finds it.
        assert!(record_matches(&conn, &pass).unwrap().is_empty());
        assert!(record_matches(&conn, &[]).unwrap().is_empty());
        let shown = of_device(&conn, dev, true).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, m1);
        assert_eq!(list(&conn, "confirmed", &[1]).unwrap().len(), 1);
        assert_eq!(open_count(&conn, &[1]).unwrap(), 0);
        // An admin restores the dismissal: an open suggestion again, and
        // only a dismissed match can be restored.
        assert_eq!(list(&conn, "dismissed", &[1]).unwrap()[0].id, m2);
        assert!(decide(&conn, m1, Decision::Restore, None).is_err());
        let back = decide(&conn, m2, Decision::Restore, None).unwrap();
        assert_eq!(back.status, "suggested");
        assert_eq!(open_count(&conn, &[1]).unwrap(), 1);
        assert!(list(&conn, "dismissed", &[1]).unwrap().is_empty());
        // The next pass keeps it (still found) and adds nothing new.
        assert!(record_matches(&conn, &pass).unwrap().is_empty());
        assert_eq!(open_count(&conn, &[1]).unwrap(), 1);
    }

    #[test]
    fn only_official_links_are_shown() {
        let (_d, conn) = db();
        let mut r = recall("1", "2026-01-01");
        r.url = Some("https://cpsc-refunds.example/claim".into());
        let id = upsert(&conn, Source::Cpsc, &r).unwrap();
        let url = |conn: &Connection| {
            let mut out = Vec::new();
            for_each(conn, |r| out.push(r.url.clone())).unwrap();
            out.remove(0)
        };
        assert_eq!(url(&conn), None);
        // A link stored before the rule (or written by hand) is not shown.
        conn.execute(
            "UPDATE recalls SET url = 'https://cpsc-refunds.example/claim' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert_eq!(url(&conn), None);
        conn.execute(
            "UPDATE recalls SET url = 'https://www.cpsc.gov/Recalls/1' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert_eq!(
            url(&conn).as_deref(),
            Some("https://www.cpsc.gov/Recalls/1")
        );
        // Each source links only to its own hosts.
        assert!(official_url(Source::SafetyGate, "https://www.cpsc.gov/Recalls/1").is_none());
        assert!(official_url(Source::Cpsc, "https://ec.europa.eu/x").is_none());
        assert!(official_url(Source::SafetyGate, "https://ec.europa.eu/x").is_some());
    }

    #[test]
    fn barcode_fields_are_named_by_whole_words() {
        for yes in [
            "EAN",
            "EAN-13",
            "ean13",
            "GTIN",
            "GTIN-14",
            "UPC",
            "UPC-A",
            "Barcode",
            "Bar code",
            "Product barcode",
            "EAN / UPC",
        ] {
            assert!(is_barcode_field(yes), "{yes}");
        }
        for no in [
            "Cleaning",
            "Upcoming service",
            "Colour",
            "Bean count",
            "Meanwhile",
            "Codebar",
            "Bar",
            "",
        ] {
            assert!(!is_barcode_field(no), "{no}");
        }
    }

    #[test]
    fn stale_suggestions_go() {
        let (_d, conn) = db();
        let r1 = upsert(&conn, Source::Cpsc, &recall("1", "2026-01-01")).unwrap();
        let dev = device(&conn, "Heater");
        record_matches(&conn, &[found(dev, r1, Confidence::Likely)]).unwrap();
        assert_eq!(open_count(&conn, &[1]).unwrap(), 1);
        record_matches(&conn, &[]).unwrap();
        assert_eq!(open_count(&conn, &[1]).unwrap(), 0);
    }

    #[test]
    fn prune_keeps_matched_and_bounds() {
        let (_d, conn) = db();
        let old = upsert(&conn, Source::Cpsc, &recall("old", "2015-01-01")).unwrap();
        let kept = upsert(&conn, Source::Cpsc, &recall("kept", "2015-01-01")).unwrap();
        upsert(&conn, Source::Cpsc, &recall("new", "2026-01-01")).unwrap();
        let dev = device(&conn, "Heater");
        record_matches(&conn, &[found(dev, kept, Confidence::Likely)]).unwrap();
        mark_report(&conn, "1", Some("2015-01-01"), None).unwrap();
        mark_report(&conn, "2", Some("2026-01-01"), Some("bad")).unwrap();
        mark_report(&conn, "2", Some("2026-01-01"), Some("bad")).unwrap();
        assert_eq!(prune(&conn, "2026-12-19").unwrap(), 1);
        let mut ids = Vec::new();
        for_each(&conn, |r| ids.push(r.id)).unwrap();
        assert!(!ids.contains(&old) && ids.contains(&kept) && ids.len() == 2);
        assert_eq!(report(&conn, "1").unwrap(), None);
        assert_eq!(report(&conn, "2").unwrap(), Some(("failed".into(), 2)));
        mark_report(&conn, "2", Some("2026-01-01"), None).unwrap();
        assert_eq!(report(&conn, "2").unwrap(), Some(("done".into(), 2)));
    }

    #[test]
    fn settings_and_state_defaults() {
        let (_d, conn) = db();
        assert_eq!(settings(&conn).unwrap(), RecallSettings::default());
        assert!(settings(&conn).unwrap().enabled(Source::SafetyGate));
        let mut s = state(&conn).unwrap();
        s.cpsc.read_until = Some("2026-12-01".into());
        set_state(&conn, &s).unwrap();
        assert_eq!(state(&conn).unwrap(), s);
        assert!(
            is_barcode_field("EAN-13") && is_barcode_field("UPC") && !is_barcode_field("Colour")
        );
    }
}
