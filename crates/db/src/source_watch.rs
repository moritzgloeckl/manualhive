//! The provenance and link-rot watch: one row per document whose
//! official source URL is checked, with the validators of the file our
//! copy came from, the last outcome and the current finding. The checks
//! themselves run in the server (`manualhive_server::linkcheck`).

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, Result, optional, settings};

/// Settings key of [`WatchSettings`].
pub const KEY: &str = "source_watch";
/// Days between two checks of a document, by default.
pub const DEFAULT_INTERVAL_DAYS: i64 = 7;
/// Allowed check intervals (days).
pub const INTERVAL_RANGE: std::ops::RangeInclusive<i64> = 1..=365;

/// Admin settings of the watch (the outbound switch `link_check` turns it
/// on and off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchSettings {
    pub interval_days: i64,
}

impl Default for WatchSettings {
    fn default() -> Self {
        WatchSettings {
            interval_days: DEFAULT_INTERVAL_DAYS,
        }
    }
}

pub fn settings(conn: &Connection) -> Result<WatchSettings> {
    Ok(settings::get(conn, KEY)?.unwrap_or_default())
}

pub fn set_settings(conn: &Connection, s: &WatchSettings) -> Result<()> {
    if !INTERVAL_RANGE.contains(&s.interval_days) {
        return Err(DbError::Invalid(format!(
            "interval_days must be between {} and {}",
            INTERVAL_RANGE.start(),
            INTERVAL_RANGE.end()
        )));
    }
    settings::set(conn, KEY, s)
}

/// What one check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Unchanged,
    /// 404/410, or the URL now serves a web page.
    Removed,
    /// ETag, Last-Modified or size changed.
    NewRevision,
    /// Not checked (robots.txt, a refused address); `message` says why.
    Skipped,
    /// The check failed (network, server error); the finding is kept.
    Error,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Unchanged => "unchanged",
            Outcome::Removed => "removed",
            Outcome::NewRevision => "new_revision",
            Outcome::Skipped => "skipped",
            Outcome::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Outcome> {
        [
            Outcome::Unchanged,
            Outcome::Removed,
            Outcome::NewRevision,
            Outcome::Skipped,
            Outcome::Error,
        ]
        .into_iter()
        .find(|o| o.as_str() == s)
    }
}

/// HTTP validators of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub size: Option<i64>,
}

impl Validators {
    pub fn is_empty(&self) -> bool {
        self.etag.is_none() && self.last_modified.is_none() && self.size.is_none()
    }
}

/// The stored state of a document's source check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub document_id: i64,
    /// The URL the validators belong to.
    pub url: String,
    /// The file our copy came from.
    #[serde(flatten)]
    pub baseline: Validators,
    /// What the server reported for a new revision.
    pub remote: Validators,
    /// ms since epoch.
    pub last_checked: Option<i64>,
    pub next_check: i64,
    pub last_outcome: Option<Outcome>,
    pub message: Option<String>,
    /// `removed` or `new_revision` while that is the current state.
    pub finding: Option<Outcome>,
    #[serde(skip)]
    pub finding_marker: Option<String>,
    pub finding_at: Option<i64>,
    /// The user dismissed the current finding.
    pub dismissed: bool,
}

const COLS: &str = "document_id, url, etag, last_modified, size, remote_etag, \
                    remote_last_modified, remote_size, last_checked, next_check, last_outcome, \
                    message, finding, finding_marker, finding_at, dismissed";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Check> {
    let outcome = |i: usize| -> rusqlite::Result<Option<Outcome>> {
        Ok(r.get::<_, Option<String>>(i)?
            .as_deref()
            .and_then(Outcome::parse))
    };
    Ok(Check {
        document_id: r.get(0)?,
        url: r.get(1)?,
        baseline: Validators {
            etag: r.get(2)?,
            last_modified: r.get(3)?,
            size: r.get(4)?,
        },
        remote: Validators {
            etag: r.get(5)?,
            last_modified: r.get(6)?,
            size: r.get(7)?,
        },
        last_checked: r.get(8)?,
        next_check: r.get(9)?,
        last_outcome: outcome(10)?,
        message: r.get(11)?,
        finding: outcome(12)?,
        finding_marker: r.get(13)?,
        finding_at: r.get(14)?,
        dismissed: r.get(15)?,
    })
}

pub fn get(conn: &Connection, document_id: i64) -> Result<Option<Check>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM source_checks WHERE document_id = ?1"),
        [document_id],
        from_row,
    ))
}

/// A document the watch looks after.
#[derive(Debug, Clone, PartialEq)]
pub struct Watched {
    pub document_id: i64,
    pub title: Option<String>,
    pub pdf_title: Option<String>,
    pub original_filename: String,
    pub source_url: String,
    /// Bytes of our copy.
    pub size: i64,
    pub mime: String,
    /// The stored check, unless the document was never checked or its
    /// source URL changed since (then the old validators do not apply).
    pub check: Option<Check>,
}

/// Documents the watch covers: stored files with a source URL that have no
/// newer version (the newest revision is the one watched).
const WATCHED: &str = "d.kind = 'file' AND d.source_url IS NOT NULL AND d.source_url <> ''
     AND NOT EXISTS (SELECT 1 FROM documents nv WHERE nv.previous_version_id = d.id)";

fn watched_from_row(r: &Row<'_>) -> rusqlite::Result<(Watched, Option<i64>)> {
    let meta: Option<String> = r.get(4)?;
    let pdf_title = meta
        .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
        .and_then(|v| v.get("Title").and_then(|t| t.as_str()).map(str::to_owned));
    Ok((
        Watched {
            document_id: r.get(0)?,
            title: r.get(1)?,
            original_filename: r.get(2)?,
            source_url: r.get(3)?,
            pdf_title,
            size: r.get(5)?,
            mime: r.get(6)?,
            check: None,
        },
        r.get(7)?,
    ))
}

fn attach(conn: &Connection, rows: Vec<(Watched, Option<i64>)>) -> Result<Vec<Watched>> {
    rows.into_iter()
        .map(|(mut w, has)| {
            if has.is_some() {
                w.check = get(conn, w.document_id)?.filter(|c| c.url == w.source_url);
            }
            Ok(w)
        })
        .collect()
}

const WATCHED_COLS: &str = "d.id, d.title, d.original_filename, d.source_url, d.pdf_metadata, \
                            d.size, d.mime, c.document_id";

/// Up to `limit` documents due at `now_ms` (never checked, URL changed, or
/// `next_check` reached), longest waiting first.
pub fn due(conn: &Connection, now_ms: i64, limit: usize) -> Result<Vec<Watched>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {WATCHED_COLS} FROM documents d
           LEFT JOIN source_checks c ON c.document_id = d.id
          WHERE {WATCHED}
            AND (c.document_id IS NULL OR c.url <> d.source_url OR c.next_check <= ?1)
          ORDER BY coalesce(c.next_check, 0), d.id
          LIMIT ?2"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt
        .query_map(params![now_ms, limit], watched_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    attach(conn, rows)
}

/// Every watched document, for the Manage → Source watch list.
pub fn all(conn: &Connection) -> Result<Vec<Watched>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {WATCHED_COLS} FROM documents d
           LEFT JOIN source_checks c ON c.document_id = d.id
          WHERE {WATCHED}
          ORDER BY d.id"
    ))?;
    let rows = stmt
        .query_map([], watched_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    attach(conn, rows)
}

/// One watched document (`None` when the watch does not cover it).
pub fn watched(conn: &Connection, document_id: i64) -> Result<Option<Watched>> {
    let row = optional(conn.query_row(
        &format!(
            "SELECT {WATCHED_COLS} FROM documents d
               LEFT JOIN source_checks c ON c.document_id = d.id
              WHERE {WATCHED} AND d.id = ?1"
        ),
        [document_id],
        watched_from_row,
    ))?;
    Ok(attach(conn, row.into_iter().collect())?.pop())
}

/// The result of one check, to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub url: String,
    pub outcome: Outcome,
    pub message: Option<String>,
    /// The new baseline (unchanged checks may fill in missing validators).
    pub baseline: Validators,
    /// The changed file's validators (new revision).
    pub remote: Validators,
    /// Identifies a finding (see the migration).
    pub marker: Option<String>,
    pub checked_at: i64,
    pub next_check: i64,
}

/// Stores a check. A removed / new-revision outcome becomes the current
/// finding (`true` is returned when it is a different finding than
/// before: the caller notifies); unchanged clears the finding; skipped and
/// error keep it.
pub fn record(conn: &Connection, document_id: i64, r: &Recorded) -> Result<bool> {
    let before = get(conn, document_id)?.filter(|c| c.url == r.url);
    let (finding, marker, finding_at, dismissed, changed) = match r.outcome {
        Outcome::Removed | Outcome::NewRevision => {
            let same = before
                .as_ref()
                .is_some_and(|b| b.finding == Some(r.outcome) && b.finding_marker == r.marker);
            if same {
                let b = before.as_ref().expect("checked above");
                (
                    Some(r.outcome),
                    r.marker.clone(),
                    b.finding_at,
                    b.dismissed,
                    false,
                )
            } else {
                (
                    Some(r.outcome),
                    r.marker.clone(),
                    Some(r.checked_at),
                    false,
                    true,
                )
            }
        }
        Outcome::Unchanged => (None, None, None, false, false),
        Outcome::Skipped | Outcome::Error => match &before {
            Some(b) => (
                b.finding,
                b.finding_marker.clone(),
                b.finding_at,
                b.dismissed,
                false,
            ),
            None => (None, None, None, false, false),
        },
    };
    let remote = if r.outcome == Outcome::NewRevision {
        r.remote.clone()
    } else if matches!(r.outcome, Outcome::Skipped | Outcome::Error) && finding.is_some() {
        before
            .as_ref()
            .map(|b| b.remote.clone())
            .unwrap_or_default()
    } else {
        Validators::default()
    };
    let message = r
        .message
        .as_deref()
        .map(|m| m.chars().take(500).collect::<String>());
    conn.execute(
        "INSERT INTO source_checks (document_id, url, etag, last_modified, size, remote_etag,
             remote_last_modified, remote_size, last_checked, next_check, last_outcome, message,
             finding, finding_marker, finding_at, dismissed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT (document_id) DO UPDATE SET
             url = excluded.url, etag = excluded.etag, last_modified = excluded.last_modified,
             size = excluded.size, remote_etag = excluded.remote_etag,
             remote_last_modified = excluded.remote_last_modified,
             remote_size = excluded.remote_size, last_checked = excluded.last_checked,
             next_check = excluded.next_check, last_outcome = excluded.last_outcome,
             message = excluded.message, finding = excluded.finding,
             finding_marker = excluded.finding_marker, finding_at = excluded.finding_at,
             dismissed = excluded.dismissed",
        params![
            document_id,
            r.url,
            r.baseline.etag,
            r.baseline.last_modified,
            r.baseline.size,
            remote.etag,
            remote.last_modified,
            remote.size,
            r.checked_at,
            r.next_check,
            r.outcome.as_str(),
            message,
            finding.map(Outcome::as_str),
            marker,
            finding_at,
            dismissed,
        ],
    )?;
    Ok(changed)
}

/// Hides the current finding until a different one appears (another
/// marker: a further revision, or the URL removed after a revision). The
/// baseline stays, so the same revision keeps matching the dismissed
/// marker and is not reported again.
pub fn dismiss(conn: &Connection, document_id: i64) -> Result<Check> {
    let c = get(conn, document_id)?.ok_or(DbError::NotFound("source check"))?;
    if c.finding.is_none() {
        return Err(DbError::Invalid("there is no finding to dismiss".into()));
    }
    conn.execute(
        "UPDATE source_checks SET dismissed = 1 WHERE document_id = ?1",
        [document_id],
    )?;
    get(conn, document_id)?.ok_or(DbError::NotFound("source check"))
}

/// Starts the watch of `document_id` (a newly imported revision) at the
/// given baseline, next checked at `next_check`.
pub fn start(
    conn: &Connection,
    document_id: i64,
    url: &str,
    baseline: &Validators,
    checked_at: i64,
    next_check: i64,
) -> Result<()> {
    record(
        conn,
        document_id,
        &Recorded {
            url: url.to_owned(),
            outcome: Outcome::Unchanged,
            message: None,
            baseline: baseline.clone(),
            remote: Validators::default(),
            marker: None,
            checked_at,
            next_check,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;
    use crate::documents::{self, Provenance};

    fn doc(conn: &Connection, c: char, url: Option<&str>) -> i64 {
        let mut d = documents::tests::new_doc(c);
        d.provenance = Provenance {
            source_url: url.map(str::to_owned),
            ..Provenance::default()
        };
        documents::insert_or_get(conn, &d).unwrap().0.id
    }

    fn rec(outcome: Outcome, marker: Option<&str>, at: i64) -> Recorded {
        Recorded {
            url: "https://example.com/a.pdf".into(),
            outcome,
            message: None,
            baseline: Validators {
                etag: Some("\"1\"".into()),
                ..Validators::default()
            },
            remote: Validators {
                etag: Some("\"2\"".into()),
                ..Validators::default()
            },
            marker: marker.map(str::to_owned),
            checked_at: at,
            next_check: at + 10,
        }
    }

    #[test]
    fn due_findings_and_versions() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let conn = db.connect().unwrap();
        let a = doc(&conn, 'a', Some("https://example.com/a.pdf"));
        let _no_url = doc(&conn, 'b', None);
        let due = due(&conn, 0, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].document_id, a);
        assert!(due[0].check.is_none());

        // A finding is new once; the same marker again is not.
        assert!(!record(&conn, a, &rec(Outcome::Unchanged, None, 100)).unwrap());
        assert!(super::due(&conn, 105, 10).unwrap().is_empty());
        assert_eq!(super::due(&conn, 110, 10).unwrap().len(), 1);
        assert!(record(&conn, a, &rec(Outcome::NewRevision, Some("e2"), 200)).unwrap());
        assert!(!record(&conn, a, &rec(Outcome::NewRevision, Some("e2"), 300)).unwrap());
        let c = get(&conn, a).unwrap().unwrap();
        assert_eq!(c.finding, Some(Outcome::NewRevision));
        assert_eq!(c.finding_at, Some(200));
        assert_eq!(c.remote.etag.as_deref(), Some("\"2\""));
        // Errors keep the finding; dismissing hides it until it changes.
        record(&conn, a, &rec(Outcome::Error, None, 400)).unwrap();
        assert!(dismiss(&conn, a).unwrap().dismissed);
        record(&conn, a, &rec(Outcome::NewRevision, Some("e2"), 500)).unwrap();
        assert!(get(&conn, a).unwrap().unwrap().dismissed);
        assert!(record(&conn, a, &rec(Outcome::Removed, Some("u"), 600)).unwrap());
        let c = get(&conn, a).unwrap().unwrap();
        assert!(!c.dismissed);
        assert_eq!(c.finding, Some(Outcome::Removed));
        record(&conn, a, &rec(Outcome::Unchanged, None, 700)).unwrap();
        assert_eq!(get(&conn, a).unwrap().unwrap().finding, None);
        assert!(dismiss(&conn, a).is_err());

        // A newer version takes over the watch; the link survives as
        // "newer version available" and is cleared when the newer one goes.
        let mut n = documents::tests::new_doc('c');
        n.provenance.source_url = Some("https://example.com/a.pdf".into());
        let newer = documents::insert_or_get(&conn, &n).unwrap().0.id;
        documents::set_previous_version(&conn, newer, a).unwrap();
        assert_eq!(
            documents::get(&conn, a).unwrap().newer_version_id,
            Some(newer)
        );
        assert_eq!(
            documents::get(&conn, newer).unwrap().previous_version_id,
            Some(a)
        );
        let ids: Vec<i64> = all(&conn).unwrap().iter().map(|w| w.document_id).collect();
        assert_eq!(ids, [newer]);
        assert!(watched(&conn, a).unwrap().is_none());
        documents::delete(&conn, newer).unwrap();
        assert_eq!(documents::get(&conn, a).unwrap().newer_version_id, None);
        assert!(documents::set_previous_version(&conn, a, a).is_err());

        // An edited source URL starts over.
        conn.execute(
            "UPDATE documents SET source_url = 'https://example.com/b.pdf' WHERE id = ?1",
            [a],
        )
        .unwrap();
        let w = watched(&conn, a).unwrap().unwrap();
        assert!(w.check.is_none());
        assert_eq!(super::due(&conn, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn interval_settings() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let conn = db.connect().unwrap();
        assert_eq!(settings(&conn).unwrap().interval_days, 7);
        set_settings(&conn, &WatchSettings { interval_days: 14 }).unwrap();
        assert_eq!(settings(&conn).unwrap().interval_days, 14);
        assert!(set_settings(&conn, &WatchSettings { interval_days: 0 }).is_err());
        assert!(set_settings(&conn, &WatchSettings { interval_days: 366 }).is_err());
    }
}
