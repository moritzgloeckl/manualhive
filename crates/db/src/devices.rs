//! Devices: the central object. A device may exist without documents.

use manualhive_core::normalize_model;
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{DbError, Json, NOW_MS, Result, affected, found, opt_trim, required};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Device {
    pub id: i64,
    pub space_id: i64,
    pub location_id: Option<i64>,
    pub brand_id: Option<i64>,
    pub name: String,
    pub category: Option<String>,
    pub device_type: Option<String>,
    pub model: Option<String>,
    pub model_normalized: Option<String>,
    pub serial: Option<String>,
    /// `YYYY-MM-DD`
    pub purchase_date: Option<String>,
    pub price_cents: Option<i64>,
    /// ISO 4217, e.g. `EUR`
    pub currency: Option<String>,
    pub seller: Option<String>,
    /// `YYYY-MM-DD`
    pub warranty_end: Option<String>,
    /// `YYYY-MM-DD`: when the warranty began (the purchase date when unset).
    pub warranty_start: Option<String>,
    /// Extended warranty: provider, policy number, what it covers.
    pub warranty_notes: Option<String>,
    pub custom_fields: Map<String, Value>,
    /// An emoji shown as the device's icon (at most 16 bytes).
    pub icon_emoji: Option<String>,
    /// The device photo in the store (`GET /api/devices/{id}/photo`).
    pub photo_sha256: Option<String>,
    pub photo_mime: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// The Homebox item the device was created from.
    pub homebox: Option<crate::integrations::HomeboxLink>,
    /// The Home Assistant device it stands for, the device
    /// registry's `id`.
    pub ha_device_id: Option<String>,
}

/// Editable device facts (create and full update).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceInput {
    pub location_id: Option<i64>,
    pub brand_id: Option<i64>,
    pub name: String,
    pub category: Option<String>,
    pub device_type: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub purchase_date: Option<String>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub seller: Option<String>,
    pub warranty_end: Option<String>,
    pub warranty_start: Option<String>,
    pub warranty_notes: Option<String>,
    pub custom_fields: Map<String, Value>,
    /// An emoji as the icon; empty or absent: none (see [`check_emoji`]).
    pub icon_emoji: Option<String>,
}

/// Most bytes of an icon emoji (a flag or a family is up to ~25 bytes;
/// the curated set stays far below).
pub const MAX_EMOJI_BYTES: usize = 16;

/// An icon emoji: trimmed, 1–16 bytes, no letters, digits, spaces or
/// ASCII punctuation (a picture, not a word).
pub fn check_emoji(v: Option<&str>) -> Result<Option<String>> {
    let Some(v) = opt_trim(v) else {
        return Ok(None);
    };
    if v.len() > MAX_EMOJI_BYTES {
        return Err(DbError::Invalid(format!(
            "icon_emoji must be one emoji (at most {MAX_EMOJI_BYTES} bytes)"
        )));
    }
    if v.chars()
        .any(|c| c.is_ascii() || c.is_alphanumeric() || c.is_whitespace() || c.is_control())
    {
        return Err(DbError::Invalid(
            "icon_emoji must be an emoji, not text".into(),
        ));
    }
    Ok(Some(v))
}

pub(crate) const COLS: &str = "id, space_id, location_id, brand_id, name, category, device_type, model, \
                    model_normalized, serial, purchase_date, price_cents, currency, seller, \
                    warranty_end, custom_fields, created_at, updated_at, icon_emoji, \
                    photo_sha256, photo_mime, warranty_start, warranty_notes, homebox_item_id, homebox_url, ha_device_id";

pub(crate) fn from_row(r: &Row<'_>) -> rusqlite::Result<Device> {
    Ok(Device {
        id: r.get(0)?,
        space_id: r.get(1)?,
        location_id: r.get(2)?,
        brand_id: r.get(3)?,
        name: r.get(4)?,
        category: r.get(5)?,
        device_type: r.get(6)?,
        model: r.get(7)?,
        model_normalized: r.get(8)?,
        serial: r.get(9)?,
        purchase_date: r.get(10)?,
        price_cents: r.get(11)?,
        currency: r.get(12)?,
        seller: r.get(13)?,
        warranty_end: r.get(14)?,
        custom_fields: r.get::<_, Json<Map<String, Value>>>(15)?.0,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        icon_emoji: r.get(18)?,
        photo_sha256: r.get(19)?,
        photo_mime: r.get(20)?,
        warranty_start: r.get(21)?,
        warranty_notes: r.get(22)?,
        homebox: r
            .get::<_, Option<String>>(23)?
            .map(|item_id| -> rusqlite::Result<_> {
                Ok(crate::integrations::HomeboxLink {
                    item_id,
                    url: r.get(24)?,
                })
            })
            .transpose()?,
        ha_device_id: r.get(25)?,
    })
}

/// Validated column values for INSERT/UPDATE.
struct Values {
    name: String,
    model: Option<String>,
    model_normalized: Option<String>,
    category: Option<String>,
    device_type: Option<String>,
    serial: Option<String>,
    purchase_date: Option<String>,
    currency: Option<String>,
    seller: Option<String>,
    warranty_end: Option<String>,
    warranty_start: Option<String>,
    warranty_notes: Option<String>,
    custom_fields: String,
    icon_emoji: Option<String>,
}

/// Longest extended-warranty note (characters).
pub const MAX_WARRANTY_NOTES_CHARS: usize = 2000;

pub(crate) fn check_date(v: Option<&str>, field: &str) -> Result<Option<String>> {
    let Some(v) = opt_trim(v) else {
        return Ok(None);
    };
    let b = v.as_bytes();
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !ok {
        return Err(DbError::Invalid(format!("{field} must be YYYY-MM-DD")));
    }
    let num = |r: std::ops::Range<usize>| v[r].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(DbError::Invalid(format!(
            "{field} is not a valid calendar date: {v}"
        )));
    }
    Ok(Some(v))
}

/// Days in `month` (1..=12) of `year` (proleptic Gregorian calendar).
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn values(conn: &Connection, space_id: i64, d: &DeviceInput) -> Result<Values> {
    if let Some(loc) = d.location_id {
        let l = crate::locations::get(conn, loc)?;
        if l.space_id != space_id {
            // Another space's location is not visible from here.
            return Err(DbError::NotFound("location"));
        }
    }
    if let Some(b) = d.brand_id {
        crate::brands::get(conn, b)?;
    }
    let model = opt_trim(d.model.as_deref());
    let model_normalized = model
        .as_deref()
        .map(normalize_model)
        .filter(|m| !m.is_empty());
    let currency = opt_trim(d.currency.as_deref()).map(|c| c.to_uppercase());
    if currency
        .as_ref()
        .is_some_and(|c| c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_alphabetic()))
    {
        return Err(DbError::Invalid("currency must be a 3-letter code".into()));
    }
    let warranty_start = check_date(d.warranty_start.as_deref(), "warranty_start")?;
    let warranty_end = check_date(d.warranty_end.as_deref(), "warranty_end")?;
    if let (Some(s), Some(e)) = (&warranty_start, &warranty_end)
        && s > e
    {
        return Err(DbError::Invalid(
            "the warranty cannot start after it ends".into(),
        ));
    }
    let warranty_notes = opt_trim(d.warranty_notes.as_deref());
    if warranty_notes
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_WARRANTY_NOTES_CHARS)
    {
        return Err(DbError::Invalid(format!(
            "warranty_notes can be at most {MAX_WARRANTY_NOTES_CHARS} characters"
        )));
    }
    Ok(Values {
        name: required(&d.name, "device name")?,
        model,
        model_normalized,
        category: opt_trim(d.category.as_deref()),
        device_type: opt_trim(d.device_type.as_deref()),
        serial: opt_trim(d.serial.as_deref()),
        purchase_date: check_date(d.purchase_date.as_deref(), "purchase_date")?,
        currency,
        seller: opt_trim(d.seller.as_deref()),
        warranty_end,
        warranty_start,
        warranty_notes,
        custom_fields: serde_json::to_string(&d.custom_fields)?,
        icon_emoji: check_emoji(d.icon_emoji.as_deref())?,
    })
}

pub fn create(conn: &Connection, space_id: i64, d: &DeviceInput) -> Result<Device> {
    crate::spaces::get(conn, space_id)?;
    let v = values(conn, space_id, d)?;
    conn.execute(
        "INSERT INTO devices (space_id, location_id, brand_id, name, category, device_type,
             model, model_normalized, serial, purchase_date, price_cents, currency, seller,
             warranty_end, custom_fields, icon_emoji, warranty_start, warranty_notes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18)",
        params![
            space_id,
            d.location_id,
            d.brand_id,
            v.name,
            v.category,
            v.device_type,
            v.model,
            v.model_normalized,
            v.serial,
            v.purchase_date,
            d.price_cents,
            v.currency,
            v.seller,
            v.warranty_end,
            v.custom_fields,
            v.icon_emoji,
            v.warranty_start,
            v.warranty_notes,
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Replaces all editable facts of a device.
pub fn update(conn: &Connection, id: i64, d: &DeviceInput) -> Result<Device> {
    let current = get(conn, id)?;
    let v = values(conn, current.space_id, d)?;
    conn.execute(
        &format!(
            "UPDATE devices SET location_id = ?2, brand_id = ?3, name = ?4, category = ?5,
                 device_type = ?6, model = ?7, model_normalized = ?8, serial = ?9,
                 purchase_date = ?10, price_cents = ?11, currency = ?12, seller = ?13,
                 warranty_end = ?14, custom_fields = ?15, icon_emoji = ?16,
                 warranty_start = ?17, warranty_notes = ?18, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            d.location_id,
            d.brand_id,
            v.name,
            v.category,
            v.device_type,
            v.model,
            v.model_normalized,
            v.serial,
            v.purchase_date,
            d.price_cents,
            v.currency,
            v.seller,
            v.warranty_end,
            v.custom_fields,
            v.icon_emoji,
            v.warranty_start,
            v.warranty_notes,
        ],
    )?;
    get(conn, id)
}

pub fn get(conn: &Connection, id: i64) -> Result<Device> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM devices WHERE id = ?1"),
            [id],
            from_row,
        ),
        "device",
    )
}

/// Devices of a space, optionally only those directly in `location_id`.
pub fn list(conn: &Connection, space_id: i64, location_id: Option<i64>) -> Result<Vec<Device>> {
    list_in(conn, &[space_id], location_id)
}

/// [`list`] for several spaces.
pub fn list_in(conn: &Connection, spaces: &[i64], location_id: Option<i64>) -> Result<Vec<Device>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM devices
         WHERE {} AND (?1 IS NULL OR location_id = ?1)
         ORDER BY name COLLATE NOCASE, id",
        crate::spaces::in_list("space_id", spaces)
    ))?;
    let rows = stmt.query_map([location_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Sets or clears the device photo; returns the previous photo's hash.
pub fn set_photo(
    conn: &Connection,
    id: i64,
    photo: Option<(&str, &str)>,
) -> Result<Option<String>> {
    let current = get(conn, id)?;
    if let Some((sha, _)) = photo
        && !manualhive_core::store::is_sha256_hex(sha)
    {
        return Err(DbError::Invalid(
            "photo hash must be 64 hex characters".into(),
        ));
    }
    conn.execute(
        &format!(
            "UPDATE devices SET photo_sha256 = ?2, photo_mime = ?3, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![id, photo.map(|p| p.0), photo.map(|p| p.1)],
    )?;
    Ok(current.photo_sha256)
}

/// Whether any document, device photo, device attachment (receipt,
/// warranty card, nameplate photo), link snapshot or nameplate draft still
/// uses the stored file `sha256`.
pub fn store_file_in_use(conn: &Connection, sha256: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM documents WHERE sha256 = ?1)
             OR EXISTS (SELECT 1 FROM devices WHERE photo_sha256 = ?1)
             OR EXISTS (SELECT 1 FROM device_attachments WHERE sha256 = ?1)
             OR EXISTS (SELECT 1 FROM document_links WHERE snapshot_sha256 = ?1)
             OR EXISTS (SELECT 1 FROM nameplate_drafts WHERE sha256 = ?1)",
        [sha256],
        |r| r.get(0),
    )?)
}

/// Every device of every space, by id (mirror, export, backup).
pub fn all(conn: &Connection) -> Result<Vec<Device>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM devices ORDER BY id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Finds devices in a space with the same brand and (normalized) model, used to
/// dedupe imports ("SMV4HCX48E/01" finds a device saved as "smv4hcx48e").
pub fn find_by_brand_model(
    conn: &Connection,
    space_id: i64,
    brand_id: i64,
    model: &str,
) -> Result<Vec<Device>> {
    let key = normalize_model(model);
    if key.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM devices
         WHERE space_id = ?1 AND brand_id = ?2 AND model_normalized = ?3 ORDER BY id"
    ))?;
    let rows = stmt.query_map((space_id, brand_id, key), from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Deletes a device with its links, pins and notes. Linked documents stay (they
/// return to the Inbox when no other device links them); labels become unassigned.
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM devices WHERE id = ?1", [id])?,
        "device",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn input(name: &str) -> DeviceInput {
        DeviceInput {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn facts_round_trip() {
        let conn = crate::open_in_memory().unwrap();
        let brand = crate::brands::get_or_create(&conn, "Bosch").unwrap();
        let kitchen = crate::locations::create(&conn, HOME, None, "Kitchen").unwrap();
        let mut custom = Map::new();
        custom.insert("water_hardness".into(), Value::from(3));
        let d = create(
            &conn,
            HOME,
            &DeviceInput {
                location_id: Some(kitchen.id),
                brand_id: Some(brand.id),
                name: " Dishwasher ".into(),
                category: Some("appliances".into()),
                model: Some("SMV4HCX48E/01".into()),
                serial: Some("FD 9901 ".into()),
                purchase_date: Some("2024-03-01".into()),
                price_cents: Some(64_900),
                currency: Some("eur".into()),
                seller: Some("".into()),
                warranty_end: Some("2026-03-01".into()),
                custom_fields: custom.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(d.name, "Dishwasher");
        assert_eq!(d.model_normalized.as_deref(), Some("SMV4HCX48E"));
        assert_eq!(d.serial.as_deref(), Some("FD 9901"));
        assert_eq!(d.currency.as_deref(), Some("EUR"));
        assert_eq!(d.seller, None);
        assert_eq!(d.custom_fields, custom);
        assert_eq!(get(&conn, d.id).unwrap(), d);

        // Warranty start and extended-warranty notes; a start after the
        // end is refused.
        let mut w = input("Dishwasher");
        w.brand_id = Some(brand.id);
        w.location_id = Some(kitchen.id);
        w.model = Some("SMV4HCX48E/01".into());
        w.warranty_start = Some("2024-03-05".into());
        w.warranty_end = Some("2029-03-05".into());
        w.warranty_notes = Some(" Extended by 3 years, policy EW-17 ".into());
        let u = update(&conn, d.id, &w).unwrap();
        assert_eq!(u.warranty_start.as_deref(), Some("2024-03-05"));
        assert_eq!(
            u.warranty_notes.as_deref(),
            Some("Extended by 3 years, policy EW-17")
        );
        w.warranty_start = Some("2030-01-01".into());
        assert!(matches!(update(&conn, d.id, &w), Err(DbError::Invalid(_))));
        w.warranty_start = None;
        w.warranty_notes = Some("x".repeat(MAX_WARRANTY_NOTES_CHARS + 1));
        assert!(matches!(update(&conn, d.id, &w), Err(DbError::Invalid(_))));

        let found = find_by_brand_model(&conn, HOME, brand.id, "smv4hcx48e").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(list(&conn, HOME, Some(kitchen.id)).unwrap().len(), 1);

        let mut edit = input("Dishwasher (old)");
        edit.model = Some("SMS2".into());
        let u = update(&conn, d.id, &edit).unwrap();
        assert_eq!(u.location_id, None);
        assert_eq!(u.model_normalized.as_deref(), Some("SMS2"));
        assert!(
            find_by_brand_model(&conn, HOME, brand.id, "SMV4HCX48E")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn validation() {
        let conn = crate::open_in_memory().unwrap();
        assert!(matches!(
            create(&conn, HOME, &input("  ")),
            Err(DbError::Invalid(_))
        ));
        let mut bad = input("X");
        bad.purchase_date = Some("01.03.2024".into());
        assert!(matches!(
            create(&conn, HOME, &bad),
            Err(DbError::Invalid(_))
        ));
        let mut bad = input("X");
        bad.currency = Some("EURO".into());
        assert!(matches!(
            create(&conn, HOME, &bad),
            Err(DbError::Invalid(_))
        ));
        let mut bad = input("X");
        bad.location_id = Some(999);
        assert!(matches!(
            create(&conn, HOME, &bad),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            create(&conn, 42, &input("X")),
            Err(DbError::NotFound(_))
        ));
        // Impossible calendar dates are invalid input, not a constraint failure.
        for date in [
            "2024-02-31",
            "2023-02-29",
            "2024-04-31",
            "2024-13-01",
            "2024-00-10",
            "0000-01-01",
            "2024-01-00",
        ] {
            let mut bad = input("X");
            bad.warranty_end = Some(date.into());
            assert!(
                matches!(create(&conn, HOME, &bad), Err(DbError::Invalid(_))),
                "{date} should be rejected"
            );
        }
        for date in ["2024-02-29", "2000-02-29", "2023-12-31", "1999-04-30"] {
            let mut ok = input("X");
            ok.purchase_date = Some(date.into());
            assert_eq!(
                create(&conn, HOME, &ok).unwrap().purchase_date.as_deref(),
                Some(date)
            );
        }
        let mut bad = input("X");
        bad.purchase_date = Some("1900-02-29".into());
        assert!(matches!(
            create(&conn, HOME, &bad),
            Err(DbError::Invalid(_))
        ));
    }

    #[test]
    fn deleting_location_keeps_device() {
        let conn = crate::open_in_memory().unwrap();
        let cellar = crate::locations::create(&conn, HOME, None, "Cellar").unwrap();
        let mut i = input("Boiler");
        i.location_id = Some(cellar.id);
        let d = create(&conn, HOME, &i).unwrap();
        crate::locations::delete(&conn, cellar.id).unwrap();
        assert_eq!(get(&conn, d.id).unwrap().location_id, None);
    }
}
