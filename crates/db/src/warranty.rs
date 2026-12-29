//! Warranty and repair facts of a device: receipt and warranty-card
//! attachments (files in the content store), the fault & repair log, and
//! the list of warranties ending soon.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::devices::check_date;
use crate::{DbError, NOW_MS, Result, affected, found, opt_trim};

/// What an attachment is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Receipt,
    WarrantyCard,
    /// A photo of the device's nameplate, kept from a nameplate draft.
    Nameplate,
}

impl AttachmentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            AttachmentKind::Receipt => "receipt",
            AttachmentKind::WarrantyCard => "warranty_card",
            AttachmentKind::Nameplate => "nameplate",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "receipt" => Some(AttachmentKind::Receipt),
            "warranty_card" => Some(AttachmentKind::WarrantyCard),
            "nameplate" => Some(AttachmentKind::Nameplate),
            _ => None,
        }
    }
}

/// A receipt, warranty card or nameplate photo of a device
/// (`GET /api/attachments/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub id: i64,
    pub device_id: i64,
    pub kind: AttachmentKind,
    pub sha256: String,
    pub mime: String,
    pub filename: String,
    pub size: i64,
    pub created_at: i64,
}

/// Most attachments a device may have (all kinds together).
pub const MAX_ATTACHMENTS_PER_DEVICE: i64 = 20;

/// MIME types an attachment may have.
pub const ATTACHMENT_MIMES: [&str; 4] =
    ["application/pdf", "image/jpeg", "image/png", "image/webp"];

const ATT_COLS: &str = "id, device_id, kind, sha256, mime, filename, size, created_at";

fn attachment_row(r: &Row<'_>) -> rusqlite::Result<Attachment> {
    let kind: String = r.get(2)?;
    Ok(Attachment {
        id: r.get(0)?,
        device_id: r.get(1)?,
        kind: AttachmentKind::parse(&kind).unwrap_or(AttachmentKind::Receipt),
        sha256: r.get(3)?,
        mime: r.get(4)?,
        filename: r.get(5)?,
        size: r.get(6)?,
        created_at: r.get(7)?,
    })
}

/// A new attachment of an already stored file.
#[derive(Debug, Clone)]
pub struct NewAttachment<'a> {
    pub device_id: i64,
    pub kind: AttachmentKind,
    pub sha256: &'a str,
    pub mime: &'a str,
    pub filename: &'a str,
    pub size: i64,
    pub created_by: Option<i64>,
}

pub fn add_attachment(conn: &Connection, a: &NewAttachment<'_>) -> Result<Attachment> {
    crate::devices::get(conn, a.device_id)?;
    if !manualhive_core::store::is_sha256_hex(a.sha256) {
        return Err(DbError::Invalid(
            "file hash must be 64 hex characters".into(),
        ));
    }
    if !ATTACHMENT_MIMES.contains(&a.mime) {
        return Err(DbError::Invalid(
            "a receipt or warranty card must be a PDF, JPEG, PNG or WebP file".into(),
        ));
    }
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM device_attachments WHERE device_id = ?1",
        [a.device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_ATTACHMENTS_PER_DEVICE {
        return Err(DbError::Conflict(format!(
            "a device can have at most {MAX_ATTACHMENTS_PER_DEVICE} attachments (receipts, warranty \
             cards and nameplate photos)"
        )));
    }
    let filename = crate::required(a.filename, "file name")?;
    conn.execute(
        "INSERT INTO device_attachments (device_id, kind, sha256, mime, filename, size, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            a.device_id,
            a.kind.as_str(),
            a.sha256,
            a.mime,
            filename,
            a.size,
            a.created_by
        ],
    )?;
    attachment(conn, conn.last_insert_rowid())
}

pub fn attachment(conn: &Connection, id: i64) -> Result<Attachment> {
    found(
        conn.query_row(
            &format!("SELECT {ATT_COLS} FROM device_attachments WHERE id = ?1"),
            [id],
            attachment_row,
        ),
        "attachment",
    )
}

/// A device's attachments: nameplate photos first, then receipts, then
/// warranty cards, oldest first.
pub fn attachments(conn: &Connection, device_id: i64) -> Result<Vec<Attachment>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ATT_COLS} FROM device_attachments WHERE device_id = ?1
         ORDER BY CASE kind WHEN 'nameplate' THEN 0 WHEN 'receipt' THEN 1 ELSE 2 END,
                  created_at, id"
    ))?;
    let rows = stmt.query_map([device_id], attachment_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every attachment (backup).
pub fn all_attachments(conn: &Connection) -> Result<Vec<Attachment>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ATT_COLS} FROM device_attachments ORDER BY id"
    ))?;
    let rows = stmt.query_map([], attachment_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Deletes an attachment; returns it (the caller removes the stored file
/// when nothing else uses it).
pub fn delete_attachment(conn: &Connection, id: i64) -> Result<Attachment> {
    let a = attachment(conn, id)?;
    conn.execute("DELETE FROM device_attachments WHERE id = ?1", [id])?;
    Ok(a)
}

// ------------------------------------------------------------ the log ----

/// A log entry: something went wrong, or something was repaired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    Fault,
    Repair,
    /// A maintenance task marked done.
    Maintenance,
}

impl LogKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            LogKind::Fault => "fault",
            LogKind::Repair => "repair",
            LogKind::Maintenance => "maintenance",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub id: i64,
    pub device_id: i64,
    pub kind: LogKind,
    /// `YYYY-MM-DD`
    pub date: String,
    pub description: String,
    pub cost_cents: Option<i64>,
    pub currency: Option<String>,
    /// Who did it (technician, shop, family member).
    pub who: Option<String>,
    /// The maintenance task this entry records (kind `maintenance`).
    pub task_id: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Editable fields of a log entry (create and full update).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogInput {
    pub kind: LogKind,
    pub date: String,
    pub description: String,
    #[serde(default)]
    pub cost_cents: Option<i64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub who: Option<String>,
}

/// Longest log description (characters).
pub const MAX_DESCRIPTION_CHARS: usize = 4000;
/// Longest "who" (characters).
pub const MAX_WHO_CHARS: usize = 200;
/// Most log entries per device.
pub const MAX_LOG_PER_DEVICE: i64 = 1000;

const LOG_COLS: &str = "id, device_id, kind, date, description, cost_cents, currency, who, \
                        created_at, updated_at, task_id";

fn log_row(r: &Row<'_>) -> rusqlite::Result<LogEntry> {
    let kind: String = r.get(2)?;
    Ok(LogEntry {
        id: r.get(0)?,
        device_id: r.get(1)?,
        kind: match kind.as_str() {
            "repair" => LogKind::Repair,
            "maintenance" => LogKind::Maintenance,
            _ => LogKind::Fault,
        },
        date: r.get(3)?,
        description: r.get(4)?,
        cost_cents: r.get(5)?,
        currency: r.get(6)?,
        who: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        task_id: r.get(10)?,
    })
}

/// Checks a text field's length in characters.
pub(crate) fn max_chars(v: &str, field: &str, max: usize) -> Result<()> {
    if v.chars().count() > max {
        return Err(DbError::Invalid(format!(
            "{field} can be at most {max} characters"
        )));
    }
    Ok(())
}

/// A validated currency (3 letters, upper case) or none.
pub(crate) fn check_currency(v: Option<&str>) -> Result<Option<String>> {
    let c = opt_trim(v).map(|c| c.to_uppercase());
    if c.as_ref()
        .is_some_and(|c| c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_alphabetic()))
    {
        return Err(DbError::Invalid("currency must be a 3-letter code".into()));
    }
    Ok(c)
}

struct LogValues {
    date: String,
    description: String,
    cost_cents: Option<i64>,
    currency: Option<String>,
    who: Option<String>,
}

fn log_values(e: &LogInput) -> Result<LogValues> {
    let date = check_date(Some(&e.date), "date")?
        .ok_or_else(|| DbError::Invalid("date is required (YYYY-MM-DD)".into()))?;
    let description = crate::required(&e.description, "description")?;
    max_chars(&description, "description", MAX_DESCRIPTION_CHARS)?;
    if e.cost_cents.is_some_and(|c| c < 0) {
        return Err(DbError::Invalid("cost must not be negative".into()));
    }
    let who = opt_trim(e.who.as_deref());
    if let Some(w) = &who {
        max_chars(w, "who", MAX_WHO_CHARS)?;
    }
    Ok(LogValues {
        date,
        description,
        cost_cents: e.cost_cents,
        currency: check_currency(e.currency.as_deref())?,
        who,
    })
}

pub fn create_log(
    conn: &Connection,
    device_id: i64,
    e: &LogInput,
    created_by: Option<i64>,
) -> Result<LogEntry> {
    crate::devices::get(conn, device_id)?;
    let v = log_values(e)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM device_log WHERE device_id = ?1",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_LOG_PER_DEVICE {
        return Err(DbError::Conflict(format!(
            "a device can have at most {MAX_LOG_PER_DEVICE} log entries"
        )));
    }
    conn.execute(
        "INSERT INTO device_log (device_id, kind, date, description, cost_cents, currency, who,
                                 created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            device_id,
            e.kind.as_str(),
            v.date,
            v.description,
            v.cost_cents,
            v.currency,
            v.who,
            created_by
        ],
    )?;
    log_entry(conn, conn.last_insert_rowid())
}

/// Logs a maintenance task marked done (kind `maintenance`, linked to the
/// task). The per-device entry limit applies.
pub fn log_maintenance(
    conn: &Connection,
    device_id: i64,
    task_id: i64,
    e: &LogInput,
    created_by: Option<i64>,
) -> Result<LogEntry> {
    let entry = create_log(conn, device_id, e, created_by)?;
    conn.execute(
        "UPDATE device_log SET task_id = ?2 WHERE id = ?1",
        params![entry.id, task_id],
    )?;
    log_entry(conn, entry.id)
}

pub fn update_log(conn: &Connection, id: i64, e: &LogInput) -> Result<LogEntry> {
    let v = log_values(e)?;
    affected(
        conn.execute(
            &format!(
                "UPDATE device_log SET kind = ?2, date = ?3, description = ?4, cost_cents = ?5,
                     currency = ?6, who = ?7, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                e.kind.as_str(),
                v.date,
                v.description,
                v.cost_cents,
                v.currency,
                v.who
            ],
        )?,
        "log entry",
    )?;
    log_entry(conn, id)
}

pub fn log_entry(conn: &Connection, id: i64) -> Result<LogEntry> {
    found(
        conn.query_row(
            &format!("SELECT {LOG_COLS} FROM device_log WHERE id = ?1"),
            [id],
            log_row,
        ),
        "log entry",
    )
}

/// A device's log, newest first.
pub fn log(conn: &Connection, device_id: i64) -> Result<Vec<LogEntry>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LOG_COLS} FROM device_log WHERE device_id = ?1 ORDER BY date DESC, id DESC"
    ))?;
    let rows = stmt.query_map([device_id], log_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_log(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM device_log WHERE id = ?1", [id])?,
        "log entry",
    )
}

// ------------------------------------------------ warranties ending ----

/// A device whose warranty ends soon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ending {
    pub device_id: i64,
    pub name: String,
    /// `YYYY-MM-DD`
    pub warranty_end: String,
    /// Whole days from `today` to the end (0: ends today).
    pub days_left: i64,
}

/// Today's date (UTC) as SQLite sees it, `YYYY-MM-DD`.
pub fn today(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT date('now')", [], |r| r.get(0))?)
}

/// Devices whose warranty ends between `today` and `today + within_days`
/// (both inclusive), soonest first. Ended warranties are not listed.
pub fn ending_within(conn: &Connection, today: &str, within_days: i64) -> Result<Vec<Ending>> {
    let today = check_date(Some(today), "today")?
        .ok_or_else(|| DbError::Invalid("today is required".into()))?;
    let mut stmt = conn.prepare(
        "SELECT id, name, warranty_end,
                CAST(julianday(warranty_end) - julianday(?1) AS INTEGER)
           FROM devices
          WHERE warranty_end IS NOT NULL AND warranty_end >= ?1
            AND warranty_end <= date(?1, '+' || ?2 || ' days')
          ORDER BY warranty_end, name COLLATE NOCASE, id",
    )?;
    let rows = stmt.query_map(params![today, within_days], |r| {
        Ok(Ending {
            device_id: r.get(0)?,
            name: r.get(1)?,
            warranty_end: r.get(2)?,
            days_left: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{self, DeviceInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn device(conn: &Connection, name: &str, end: Option<&str>) -> i64 {
        devices::create(
            conn,
            HOME,
            &DeviceInput {
                name: name.into(),
                warranty_end: end.map(Into::into),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    #[test]
    fn attachments_validate_and_cascade() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Kettle", None);
        let sha = "ab".repeat(32);
        let new = |kind, mime: &'static str| NewAttachment {
            device_id: dev,
            kind,
            sha256: &sha,
            mime,
            filename: " receipt.pdf ",
            size: 10,
            created_by: None,
        };
        let card = add_attachment(&conn, &new(AttachmentKind::WarrantyCard, "image/png")).unwrap();
        let receipt =
            add_attachment(&conn, &new(AttachmentKind::Receipt, "application/pdf")).unwrap();
        assert_eq!(receipt.filename, "receipt.pdf");
        let list = attachments(&conn, dev).unwrap();
        assert_eq!(
            list.iter().map(|a| a.id).collect::<Vec<_>>(),
            [receipt.id, card.id]
        );
        assert!(matches!(
            add_attachment(&conn, &new(AttachmentKind::Receipt, "text/html")),
            Err(DbError::Invalid(_))
        ));
        assert!(devices::store_file_in_use(&conn, &sha).unwrap());
        assert_eq!(delete_attachment(&conn, card.id).unwrap().id, card.id);
        assert!(matches!(
            delete_attachment(&conn, card.id),
            Err(DbError::NotFound(_))
        ));
        for _ in 1..MAX_ATTACHMENTS_PER_DEVICE {
            add_attachment(&conn, &new(AttachmentKind::Receipt, "image/jpeg")).unwrap();
        }
        assert!(matches!(
            add_attachment(&conn, &new(AttachmentKind::Receipt, "image/jpeg")),
            Err(DbError::Conflict(_))
        ));
        devices::delete(&conn, dev).unwrap();
        assert!(all_attachments(&conn).unwrap().is_empty());
        assert!(!devices::store_file_in_use(&conn, &sha).unwrap());
    }

    #[test]
    fn log_round_trip_and_validation() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Washer", None);
        let input = |kind, date: &str, desc: &str| LogInput {
            kind,
            date: date.into(),
            description: desc.into(),
            cost_cents: None,
            currency: None,
            who: None,
        };
        let fault = create_log(
            &conn,
            dev,
            &input(LogKind::Fault, "2025-01-10", "E18"),
            None,
        )
        .unwrap();
        let mut rep = input(LogKind::Repair, "2025-01-20", " Pump replaced ");
        rep.cost_cents = Some(12_900);
        rep.currency = Some("eur".into());
        rep.who = Some("Service Meyer".into());
        let repair = create_log(&conn, dev, &rep, None).unwrap();
        assert_eq!(repair.description, "Pump replaced");
        assert_eq!(repair.currency.as_deref(), Some("EUR"));
        assert_eq!(
            log(&conn, dev)
                .unwrap()
                .iter()
                .map(|e| e.id)
                .collect::<Vec<_>>(),
            [repair.id, fault.id]
        );
        for bad in [
            input(LogKind::Fault, "2025-02-30", "x"),
            input(LogKind::Fault, "", "x"),
            input(LogKind::Fault, "2025-01-01", "  "),
            LogInput {
                cost_cents: Some(-1),
                ..input(LogKind::Repair, "2025-01-01", "x")
            },
        ] {
            assert!(matches!(
                create_log(&conn, dev, &bad, None),
                Err(DbError::Invalid(_))
            ));
        }
        let u = update_log(
            &conn,
            fault.id,
            &input(LogKind::Fault, "2025-01-11", "E18 again"),
        )
        .unwrap();
        assert_eq!(u.date, "2025-01-11");
        delete_log(&conn, fault.id).unwrap();
        assert!(matches!(
            update_log(&conn, fault.id, &input(LogKind::Fault, "2025-01-11", "x")),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            create_log(&conn, 999, &input(LogKind::Fault, "2025-01-11", "x"), None),
            Err(DbError::NotFound(_))
        ));
    }

    #[test]
    fn warranties_ending_soon() {
        let conn = crate::open_in_memory().unwrap();
        device(&conn, "Ended", Some("2026-03-31"));
        let today = device(&conn, "Today", Some("2026-04-01"));
        let soon = device(&conn, "Soon", Some("2026-05-01"));
        device(&conn, "Later", Some("2026-06-01"));
        device(&conn, "None", None);
        let list = ending_within(&conn, "2026-04-01", 60).unwrap();
        assert_eq!(
            list.iter()
                .map(|e| (e.device_id, e.days_left))
                .collect::<Vec<_>>(),
            [(today, 0), (soon, 30)]
        );
        assert_eq!(ending_within(&conn, "2026-04-01", 0).unwrap().len(), 1);
        assert!(matches!(
            ending_within(&conn, "soon", 1),
            Err(DbError::Invalid(_))
        ));
        assert_eq!(today_len(&conn), 10);
    }

    fn today_len(conn: &Connection) -> usize {
        today(conn).unwrap().len()
    }
}
