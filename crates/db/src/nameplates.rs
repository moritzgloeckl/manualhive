//! Nameplate drafts: photos of appliance nameplates waiting for
//! review. A draft holds the re-encoded photo (in the content store), the
//! OCR text and the fields read from it; the user accepts it as a new
//! device, merges it into an existing one or discards it. Each new draft
//! gets a `nameplate` job ([`crate::jobs::enqueue_nameplate`]) that the
//! ingest workers run.

use manualhive_core::nameplate::Nameplate;
use manualhive_core::normalize_model;
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::devices::{self, Device};
use crate::{DbError, NOW_MS, Result, brands, found, jobs, opt_trim, required};

/// Most drafts waiting at once (per space).
pub const MAX_DRAFTS: i64 = 200;
/// Job priority of nameplate OCR: below document preparation, above page
/// OCR (a person is waiting for the review list).
pub const JOB_PRIORITY: i64 = 5;
/// Most characters of OCR text kept.
pub const MAX_OCR_TEXT: usize = 20_000;

/// OCR state of a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
    /// Waiting for OCR.
    Pending,
    /// Read (fields filled where something was found).
    Ready,
    /// OCR failed for good; the fields can be filled by hand.
    Failed,
}

impl DraftStatus {
    fn parse(s: &str) -> Self {
        match s {
            "ready" => DraftStatus::Ready,
            "failed" => DraftStatus::Failed,
            _ => DraftStatus::Pending,
        }
    }
}

/// A nameplate draft (`GET /api/nameplates`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Draft {
    pub id: i64,
    pub space_id: i64,
    /// The photo in the store (`GET /api/nameplates/{id}/photo`).
    pub sha256: String,
    pub size: i64,
    pub filename: String,
    pub status: DraftStatus,
    pub error: Option<String>,
    pub ocr_text: String,
    /// Degrees clockwise the photo was turned for the best reading.
    pub rotation: i64,
    pub name: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    /// `YYYY-MM` when read from the plate (free text once edited).
    pub production_date: Option<String>,
    pub device_type: Option<String>,
    /// Whether the user edited the fields (OCR no longer overwrites them).
    pub edited: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str = "id, space_id, sha256, size, filename, status, error, ocr_text, rotation, \
                    name, brand, model, serial, production_date, device_type, edited, \
                    created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Draft> {
    let status: String = r.get(5)?;
    Ok(Draft {
        id: r.get(0)?,
        space_id: r.get(1)?,
        sha256: r.get(2)?,
        size: r.get(3)?,
        filename: r.get(4)?,
        status: DraftStatus::parse(&status),
        error: r.get(6)?,
        ocr_text: r.get(7)?,
        rotation: r.get(8)?,
        name: r.get(9)?,
        brand: r.get(10)?,
        model: r.get(11)?,
        serial: r.get(12)?,
        production_date: r.get(13)?,
        device_type: r.get(14)?,
        edited: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

/// A new draft of an already stored photo.
#[derive(Debug, Clone)]
pub struct NewDraft<'a> {
    pub space_id: i64,
    pub sha256: &'a str,
    pub size: i64,
    pub filename: &'a str,
    pub created_by: Option<i64>,
}

/// Adds a draft and queues its OCR job, or returns the existing draft of the
/// same photo. The flag is `true` when the draft is new.
pub fn insert_or_get(conn: &Connection, d: &NewDraft<'_>) -> Result<(Draft, bool)> {
    if !manualhive_core::store::is_sha256_hex(d.sha256) {
        return Err(DbError::Invalid(
            "photo hash must be 64 hex characters".into(),
        ));
    }
    if let Some(existing) = by_sha256(conn, d.sha256)? {
        return Ok((existing, false));
    }
    let waiting: i64 = conn.query_row(
        "SELECT count(*) FROM nameplate_drafts WHERE space_id = ?1",
        [d.space_id],
        |r| r.get(0),
    )?;
    if waiting >= MAX_DRAFTS {
        return Err(DbError::Conflict(format!(
            "at most {MAX_DRAFTS} nameplate photos can wait for review; review some first"
        )));
    }
    let filename = required(d.filename, "file name")?;
    let filename: String = filename.chars().take(255).collect();
    conn.execute(
        "INSERT INTO nameplate_drafts (space_id, sha256, size, filename, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![d.space_id, d.sha256, d.size, filename, d.created_by],
    )?;
    let id = conn.last_insert_rowid();
    jobs::enqueue_nameplate(conn, id, JOB_PRIORITY)?;
    Ok((get(conn, id)?, true))
}

pub fn get(conn: &Connection, id: i64) -> Result<Draft> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM nameplate_drafts WHERE id = ?1"),
            [id],
            from_row,
        ),
        "nameplate draft",
    )
}

fn by_sha256(conn: &Connection, sha256: &str) -> Result<Option<Draft>> {
    crate::optional(conn.query_row(
        &format!("SELECT {COLS} FROM nameplate_drafts WHERE sha256 = ?1"),
        [sha256],
        from_row,
    ))
}

/// Drafts of a space, oldest first (the order the photos were chosen in).
pub fn list(conn: &Connection, space_id: i64) -> Result<Vec<Draft>> {
    list_in(conn, &[space_id])
}

/// [`list`] for several spaces.
pub fn list_in(conn: &Connection, spaces: &[i64]) -> Result<Vec<Draft>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM nameplate_drafts WHERE {} ORDER BY created_at, id",
        crate::spaces::in_list("space_id", spaces)
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every draft (backup).
pub fn all(conn: &Connection) -> Result<Vec<Draft>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM nameplate_drafts ORDER BY id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What OCR read from a draft's photo.
#[derive(Debug, Clone, Default)]
pub struct OcrResult {
    pub text: String,
    pub rotation: i64,
    pub fields: Nameplate,
}

fn cap(v: Option<&str>, max: usize) -> Option<String> {
    opt_trim(v).map(|s| s.chars().take(max).collect())
}

/// Stores the OCR result: the draft becomes `ready`; the fields are replaced
/// unless the user edited them. Returns `false` when the draft is gone.
pub fn set_ocr_result(conn: &Connection, id: i64, r: &OcrResult) -> Result<bool> {
    let text: String = r.text.chars().take(MAX_OCR_TEXT).collect();
    let f = &r.fields;
    let n = conn.execute(
        &format!(
            "UPDATE nameplate_drafts SET status = 'ready', error = NULL, ocr_text = ?2,
                 rotation = ?3, updated_at = {NOW_MS},
                 name = CASE WHEN edited THEN name ELSE ?4 END,
                 brand = CASE WHEN edited THEN brand ELSE ?5 END,
                 model = CASE WHEN edited THEN model ELSE ?6 END,
                 serial = CASE WHEN edited THEN serial ELSE ?7 END,
                 production_date = CASE WHEN edited THEN production_date ELSE ?8 END,
                 device_type = CASE WHEN edited THEN device_type ELSE ?9 END
             WHERE id = ?1"
        ),
        params![
            id,
            text,
            r.rotation,
            cap(f.suggested_name().as_deref(), 200),
            cap(f.brand.as_deref(), 200),
            cap(f.model.as_deref(), 200),
            cap(f.serial.as_deref(), 200),
            cap(f.production_date.as_deref(), 40),
            cap(f.device_type.as_deref(), 200),
        ],
    )?;
    Ok(n == 1)
}

/// Marks a draft's OCR as failed for good (the fields stay editable).
pub fn set_failed(conn: &Connection, id: i64, error: &str) -> Result<()> {
    let error: String = error.chars().take(500).collect();
    conn.execute(
        &format!(
            "UPDATE nameplate_drafts SET status = 'failed', error = ?2, updated_at = {NOW_MS}
             WHERE id = ?1 AND status = 'pending'"
        ),
        params![id, error],
    )?;
    Ok(())
}

/// Reads the photo again: the draft goes back to `pending` with a new job.
pub fn requeue(conn: &Connection, id: i64) -> Result<Draft> {
    get(conn, id)?;
    conn.execute(
        &format!(
            "UPDATE nameplate_drafts SET status = 'pending', error = NULL, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        [id],
    )?;
    jobs::enqueue_nameplate(conn, id, JOB_PRIORITY)?;
    get(conn, id)
}

/// The user's version of a draft's fields (`PUT /api/nameplates/{id}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftFields {
    pub name: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub production_date: Option<String>,
    pub device_type: Option<String>,
}

impl DraftFields {
    fn check(&self) -> Result<()> {
        for (field, v, max) in [
            ("name", &self.name, 200),
            ("brand", &self.brand, 200),
            ("model", &self.model, 200),
            ("serial", &self.serial, 200),
            ("production_date", &self.production_date, 40),
            ("device_type", &self.device_type, 200),
        ] {
            if v.as_deref().is_some_and(|s| s.trim().chars().count() > max) {
                return Err(DbError::Invalid(format!(
                    "{field} can be at most {max} characters"
                )));
            }
        }
        Ok(())
    }
}

/// Replaces a draft's fields with the user's (marks it edited).
pub fn update(conn: &Connection, id: i64, f: &DraftFields) -> Result<Draft> {
    f.check()?;
    get(conn, id)?;
    conn.execute(
        &format!(
            "UPDATE nameplate_drafts SET name = ?2, brand = ?3, model = ?4, serial = ?5,
                 production_date = ?6, device_type = ?7, edited = 1, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            opt_trim(f.name.as_deref()),
            opt_trim(f.brand.as_deref()),
            opt_trim(f.model.as_deref()),
            opt_trim(f.serial.as_deref()),
            opt_trim(f.production_date.as_deref()),
            opt_trim(f.device_type.as_deref()),
        ],
    )?;
    get(conn, id)
}

/// Deletes a draft (its job goes with it); returns it so the caller can
/// remove the photo when nothing else uses it.
pub fn delete(conn: &Connection, id: i64) -> Result<Draft> {
    let d = get(conn, id)?;
    conn.execute("DELETE FROM nameplate_drafts WHERE id = ?1", [id])?;
    Ok(d)
}

/// Devices of the space with the same model ([`normalize_model`]: the
/// variant after `/` and separators do not matter) and, when both have one,
/// the same brand.
pub fn matching_devices(
    conn: &Connection,
    space_id: i64,
    brand: Option<&str>,
    model: Option<&str>,
) -> Result<Vec<Device>> {
    let key = model.map(normalize_model).unwrap_or_default();
    if key.is_empty() {
        return Ok(Vec::new());
    }
    let brand_id = match brand {
        Some(b) => brands::resolve(conn, b)?.map(|b| b.id),
        None => None,
    };
    let unknown_brand = brand.is_some_and(|b| !b.trim().is_empty()) && brand_id.is_none();
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM devices
         WHERE space_id = ?1 AND model_normalized = ?2
           AND (?3 IS NULL OR brand_id IS NULL OR brand_id = ?3)
           AND NOT (?4 AND brand_id IS NOT NULL)
         ORDER BY id",
        devices::COLS
    ))?;
    let rows = stmt.query_map(
        params![space_id, key, brand_id, unknown_brand],
        devices::from_row,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::DeviceInput;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn new(conn: &Connection, c: char) -> (Draft, bool) {
        insert_or_get(
            conn,
            &NewDraft {
                space_id: HOME,
                sha256: &c.to_string().repeat(64),
                size: 10,
                filename: "plate.jpg",
                created_by: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn drafts_are_deduped_queued_and_read() {
        let conn = crate::open_in_memory().unwrap();
        let (d, created) = new(&conn, 'a');
        assert!(created);
        assert_eq!(d.status, DraftStatus::Pending);
        let (again, created) = new(&conn, 'a');
        assert!(!created);
        assert_eq!(again.id, d.id);
        let job = jobs::claim(&conn, 4).unwrap();
        assert_eq!(job.len(), 1);
        assert_eq!(job[0].kind, "nameplate");
        assert_eq!(job[0].nameplate_id, Some(d.id));
        assert_eq!(job[0].document_id, None);
        // A second draft gets its own job (the unique index includes it).
        let (d2, _) = new(&conn, 'b');
        assert!(!jobs::claim(&conn, 4).unwrap().is_empty());

        let fields =
            manualhive_core::nameplate::parse("BOSCH\nE-Nr. SMV4HCX48E/01\nS/N 1234567", &[]);
        assert!(
            set_ocr_result(
                &conn,
                d.id,
                &OcrResult {
                    text: "BOSCH".into(),
                    rotation: 90,
                    fields,
                }
            )
            .unwrap()
        );
        let d = get(&conn, d.id).unwrap();
        assert_eq!(d.status, DraftStatus::Ready);
        assert_eq!(d.rotation, 90);
        assert_eq!(d.brand.as_deref(), Some("Bosch"));
        assert_eq!(d.model.as_deref(), Some("SMV4HCX48E/01"));
        assert_eq!(d.serial.as_deref(), Some("1234567"));
        assert_eq!(d.name.as_deref(), Some("Bosch SMV4HCX48E"));

        // Edited fields survive a later OCR run.
        let d = update(
            &conn,
            d.id,
            &DraftFields {
                name: Some(" Kitchen dishwasher ".into()),
                model: Some("SMV4HCX48E".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d.edited);
        assert_eq!(d.name.as_deref(), Some("Kitchen dishwasher"));
        assert_eq!(d.brand, None);
        set_ocr_result(&conn, d.id, &OcrResult::default()).unwrap();
        assert_eq!(
            get(&conn, d.id).unwrap().name.as_deref(),
            Some("Kitchen dishwasher")
        );

        set_failed(&conn, d2.id, "tesseract crashed").unwrap();
        let d2 = get(&conn, d2.id).unwrap();
        assert_eq!(d2.status, DraftStatus::Failed);
        assert_eq!(requeue(&conn, d2.id).unwrap().status, DraftStatus::Pending);

        assert_eq!(list(&conn, HOME).unwrap().len(), 2);
        assert!(crate::devices::store_file_in_use(&conn, &"a".repeat(64)).unwrap());
        delete(&conn, d.id).unwrap();
        assert!(!crate::devices::store_file_in_use(&conn, &"a".repeat(64)).unwrap());
        // Its job went with it.
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM jobs WHERE nameplate_id = ?1",
                [d.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        assert!(update(&conn, d.id, &DraftFields::default()).is_err());
        assert!(
            update(
                &conn,
                d2.id,
                &DraftFields {
                    serial: Some("x".repeat(201)),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn matching_by_normalized_model_and_brand() {
        let conn = crate::open_in_memory().unwrap();
        let bosch = brands::get_or_create(&conn, "Bosch").unwrap();
        let miele = brands::get_or_create(&conn, "Miele").unwrap();
        let mk = |name: &str, brand: Option<i64>, model: &str| {
            devices::create(
                &conn,
                HOME,
                &DeviceInput {
                    name: name.into(),
                    brand_id: brand,
                    model: Some(model.into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
        };
        let a = mk("Dishwasher", Some(bosch.id), "smv4hcx48e");
        let b = mk("Unbranded", None, "SMV4HCX48E");
        let _c = mk("Other brand", Some(miele.id), "SMV4HCX48E");
        let ids = |v: Vec<Device>| v.into_iter().map(|d| d.id).collect::<Vec<_>>();
        let m = matching_devices(&conn, HOME, Some("BOSCH"), Some("SMV4HCX48E/01")).unwrap();
        assert_eq!(ids(m), [a, b]);
        let m = matching_devices(&conn, HOME, None, Some("SMV 4HCX-48E")).unwrap();
        assert_eq!(m.len(), 3);
        // A brand the household does not know matches unbranded devices only.
        let m = matching_devices(&conn, HOME, Some("Acme"), Some("SMV4HCX48E")).unwrap();
        assert_eq!(ids(m), [b]);
        assert!(
            matching_devices(&conn, HOME, Some("Bosch"), None)
                .unwrap()
                .is_empty()
        );
    }
}
