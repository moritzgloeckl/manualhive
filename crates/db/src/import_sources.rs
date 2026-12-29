//! Import sources: the watch folder and e-mail (IMAP) import. One
//! row per source with its settings, the IMAP password (write-only in the
//! API), the poller's memory across restarts and the status counters shown
//! under Manage → Import sources.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{DbError, NOW_MS, Result, affected};

/// The watch folder.
pub const WATCH: &str = "watch";
/// E-mail import over IMAP.
pub const EMAIL: &str = "email";

/// One import source as the API shows it (never the secret).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportSource {
    pub source: String,
    pub enabled: bool,
    pub config: Map<String, Value>,
    /// Whether a password is stored.
    pub secret_set: bool,
    /// ms since epoch
    pub last_poll_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub imported: i64,
    pub duplicates: i64,
    pub failed: i64,
    pub ignored: i64,
    pub last_import_at: Option<i64>,
}

/// What one poll did, added to the counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// New documents.
    pub imported: i64,
    /// Content that was already in the library.
    pub duplicates: i64,
    /// Files or attachments that could not be imported.
    pub failed: i64,
    /// Mails skipped (sender not on the allow-list, nothing to import).
    pub ignored: i64,
}

impl Counts {
    pub fn add(&mut self, other: Counts) {
        self.imported += other.imported;
        self.duplicates += other.duplicates;
        self.failed += other.failed;
        self.ignored += other.ignored;
    }
}

fn check(source: &str) -> Result<()> {
    if matches!(source, WATCH | EMAIL) {
        Ok(())
    } else {
        Err(DbError::NotFound("import source"))
    }
}

fn json_map(raw: &str) -> Map<String, Value> {
    serde_json::from_str(raw).unwrap_or_default()
}

pub fn get(conn: &Connection, source: &str) -> Result<ImportSource> {
    check(source)?;
    let row = conn
        .query_row(
            "SELECT source, enabled, config, secret IS NOT NULL, last_poll_at, last_success_at,
                    last_error, imported, duplicates, failed, ignored, last_import_at
               FROM import_sources WHERE source = ?1",
            [source],
            |r| {
                Ok(ImportSource {
                    source: r.get(0)?,
                    enabled: r.get(1)?,
                    config: json_map(&r.get::<_, String>(2)?),
                    secret_set: r.get(3)?,
                    last_poll_at: r.get(4)?,
                    last_success_at: r.get(5)?,
                    last_error: r.get(6)?,
                    imported: r.get(7)?,
                    duplicates: r.get(8)?,
                    failed: r.get(9)?,
                    ignored: r.get(10)?,
                    last_import_at: r.get(11)?,
                })
            },
        )
        .optional()?;
    row.ok_or(DbError::NotFound("import source"))
}

/// Both sources, watch folder first.
pub fn list(conn: &Connection) -> Result<Vec<ImportSource>> {
    Ok(vec![get(conn, WATCH)?, get(conn, EMAIL)?])
}

/// The stored secret (IMAP password).
pub fn secret(conn: &Connection, source: &str) -> Result<Option<String>> {
    check(source)?;
    Ok(conn.query_row(
        "SELECT secret FROM import_sources WHERE source = ?1",
        [source],
        |r| r.get(0),
    )?)
}

/// What to do with the stored secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretChange {
    Keep,
    Clear,
    Set(String),
}

/// Replaces the settings (already validated by the caller). A changed
/// config resets the error shown, so the next poll's result is what the
/// admin sees.
pub fn update(
    conn: &Connection,
    source: &str,
    enabled: bool,
    config: &Map<String, Value>,
    secret: &SecretChange,
) -> Result<ImportSource> {
    check(source)?;
    let config = serde_json::to_string(config)?;
    let n = conn.execute(
        &format!(
            "UPDATE import_sources SET enabled = ?2, config = ?3, last_error = NULL,
                 updated_at = {NOW_MS} WHERE source = ?1"
        ),
        params![source, enabled, config],
    )?;
    affected(n, "import source")?;
    match secret {
        SecretChange::Keep => {}
        SecretChange::Clear => {
            conn.execute(
                "UPDATE import_sources SET secret = NULL WHERE source = ?1",
                [source],
            )?;
        }
        SecretChange::Set(s) => {
            conn.execute(
                "UPDATE import_sources SET secret = ?2 WHERE source = ?1",
                params![source, s],
            )?;
        }
    }
    get(conn, source)
}

/// The poller's memory (JSON object).
pub fn state(conn: &Connection, source: &str) -> Result<Map<String, Value>> {
    check(source)?;
    let raw: String = conn.query_row(
        "SELECT state FROM import_sources WHERE source = ?1",
        [source],
        |r| r.get(0),
    )?;
    Ok(json_map(&raw))
}

pub fn set_state(conn: &Connection, source: &str, state: &Map<String, Value>) -> Result<()> {
    check(source)?;
    conn.execute(
        "UPDATE import_sources SET state = ?2 WHERE source = ?1",
        params![source, serde_json::to_string(state)?],
    )?;
    Ok(())
}

/// Adds what a poll (or part of one) imported to the counters.
pub fn add_counts(conn: &Connection, source: &str, c: Counts, now_ms: i64) -> Result<()> {
    check(source)?;
    conn.execute(
        "UPDATE import_sources SET imported = imported + ?2, duplicates = duplicates + ?3,
             failed = failed + ?4, ignored = ignored + ?5,
             last_import_at = CASE WHEN ?2 + ?3 > 0 THEN ?6 ELSE last_import_at END
         WHERE source = ?1",
        params![
            source,
            c.imported,
            c.duplicates,
            c.failed,
            c.ignored,
            now_ms
        ],
    )?;
    Ok(())
}

/// Records the end of a poll: when, and its error (`None`: it worked).
pub fn record_poll(
    conn: &Connection,
    source: &str,
    now_ms: i64,
    error: Option<&str>,
) -> Result<()> {
    check(source)?;
    conn.execute(
        "UPDATE import_sources SET last_poll_at = ?2, last_error = ?3,
             last_success_at = CASE WHEN ?3 IS NULL THEN ?2 ELSE last_success_at END
         WHERE source = ?1",
        params![source, now_ms, error],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;
    use serde_json::json;

    #[test]
    fn settings_secret_state_and_counters() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let conn = db.connect().unwrap();
        let all = list(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].enabled, "the watch folder is on by default");
        assert!(!all[1].enabled, "e-mail is off until configured");
        assert!(get(&conn, "ftp").is_err());

        let cfg = json!({"host": "imap.example.com"})
            .as_object()
            .unwrap()
            .clone();
        let s = update(&conn, EMAIL, true, &cfg, &SecretChange::Set("pw".into())).unwrap();
        assert!(s.secret_set && s.enabled);
        assert_eq!(s.config["host"], "imap.example.com");
        assert_eq!(secret(&conn, EMAIL).unwrap().as_deref(), Some("pw"));
        update(&conn, EMAIL, true, &cfg, &SecretChange::Keep).unwrap();
        assert_eq!(secret(&conn, EMAIL).unwrap().as_deref(), Some("pw"));
        let s = update(&conn, EMAIL, false, &cfg, &SecretChange::Clear).unwrap();
        assert!(!s.secret_set);

        let st = json!({"INBOX": {"uidvalidity": 3, "last_uid": 9}});
        set_state(&conn, EMAIL, st.as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(state(&conn, EMAIL).unwrap()), st);

        add_counts(
            &conn,
            WATCH,
            Counts {
                imported: 2,
                duplicates: 1,
                failed: 1,
                ignored: 0,
            },
            42,
        )
        .unwrap();
        record_poll(&conn, WATCH, 50, Some("boom")).unwrap();
        let w = get(&conn, WATCH).unwrap();
        assert_eq!((w.imported, w.duplicates, w.failed), (2, 1, 1));
        assert_eq!(w.last_import_at, Some(42));
        assert_eq!(w.last_error.as_deref(), Some("boom"));
        assert_eq!(w.last_success_at, None);
        record_poll(&conn, WATCH, 60, None).unwrap();
        let w = get(&conn, WATCH).unwrap();
        assert_eq!((w.last_poll_at, w.last_success_at), (Some(60), Some(60)));
        assert_eq!(w.last_error, None);
    }
}
