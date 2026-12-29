//! Brands: normalized entities with aliases. "BOSCH", "Bosch" and
//! "Robert Bosch GmbH" resolve to the same row.

use manualhive_core::normalize_brand;
use rusqlite::{Connection, Row};
use serde::Serialize;

use crate::{DbError, Result, found, optional, required};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Brand {
    pub id: i64,
    /// Display name (first spelling seen, editable).
    pub name: String,
    /// Comparison key, see [`manualhive_core::normalize_brand`].
    pub normalized: String,
}

const COLS: &str = "id, name, normalized";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Brand> {
    Ok(Brand {
        id: r.get(0)?,
        name: r.get(1)?,
        normalized: r.get(2)?,
    })
}

fn key(name: &str) -> Result<String> {
    let k = normalize_brand(name);
    if k.is_empty() {
        Err(DbError::Invalid(format!("not a brand name: {name:?}")))
    } else {
        Ok(k)
    }
}

pub fn get(conn: &Connection, id: i64) -> Result<Brand> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM brands WHERE id = ?1"),
            [id],
            from_row,
        ),
        "brand",
    )
}

/// Finds the brand for any spelling: by normalized key, then by alias.
pub fn resolve(conn: &Connection, name: &str) -> Result<Option<Brand>> {
    let k = normalize_brand(name);
    if k.is_empty() {
        return Ok(None);
    }
    optional(conn.query_row(
        &format!(
            "SELECT {COLS} FROM brands WHERE normalized = ?1
             UNION ALL
             SELECT b.id, b.name, b.normalized FROM brand_aliases a
               JOIN brands b ON b.id = a.brand_id WHERE a.alias = ?1
             LIMIT 1"
        ),
        [&k],
        from_row,
    ))
}

/// Returns the existing brand for `name` or creates it.
pub fn get_or_create(conn: &Connection, name: &str) -> Result<Brand> {
    let display = required(name, "brand name")?;
    if let Some(b) = resolve(conn, &display)? {
        return Ok(b);
    }
    let k = key(&display)?;
    conn.execute(
        "INSERT INTO brands (name, normalized) VALUES (?1, ?2)",
        (&display, &k),
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Adds an alternative spelling for a brand. Fails if the spelling is already
/// another brand's key or alias.
pub fn add_alias(conn: &Connection, brand_id: i64, alias: &str) -> Result<()> {
    let k = key(alias)?;
    if let Some(existing) = resolve(conn, alias)? {
        if existing.id == brand_id {
            return Ok(());
        }
        return Err(DbError::Invalid(format!(
            "{alias:?} already belongs to brand {:?}",
            existing.name
        )));
    }
    get(conn, brand_id)?;
    conn.execute(
        "INSERT INTO brand_aliases (alias, brand_id) VALUES (?1, ?2)",
        (&k, brand_id),
    )?;
    Ok(())
}

pub fn list(conn: &Connection) -> Result<Vec<Brand>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM brands ORDER BY name COLLATE NOCASE"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_resolve_to_one_brand() {
        let conn = crate::open_in_memory().unwrap();
        let a = get_or_create(&conn, "BOSCH").unwrap();
        let b = get_or_create(&conn, "Robert Bosch GmbH").unwrap();
        let c = get_or_create(&conn, " bosch ").unwrap();
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a.name, "BOSCH");
        assert_eq!(a.normalized, "bosch");
        assert_eq!(list(&conn).unwrap().len(), 1);
        assert!(get_or_create(&conn, "--").is_err());
        assert_eq!(resolve(&conn, "").unwrap(), None);
    }

    #[test]
    fn aliases() {
        let conn = crate::open_in_memory().unwrap();
        let bsh = get_or_create(&conn, "Bosch").unwrap();
        let siemens = get_or_create(&conn, "Siemens").unwrap();
        add_alias(&conn, bsh.id, "BSH Hausgeräte").unwrap();
        add_alias(&conn, bsh.id, "bsh hausgerate").unwrap(); // idempotent
        assert_eq!(
            resolve(&conn, "BSH HAUSGERÄTE GmbH").unwrap(),
            Some(bsh.clone())
        );
        assert_eq!(get_or_create(&conn, "BSH Hausgeräte").unwrap(), bsh);
        assert!(add_alias(&conn, siemens.id, "BSH Hausgeräte").is_err());
        assert!(add_alias(&conn, siemens.id, "Bosch").is_err());
    }
}
