//! Locations ("Kitchen", "Basement › Boiler room"), nestable within a space.
//! Deleting a location moves its child locations and devices up to the top level.

use rusqlite::{Connection, Row};
use serde::Serialize;

use crate::{DbError, NOW_MS, Result, affected, found, required};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    pub id: i64,
    pub space_id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub sort: i64,
}

const COLS: &str = "id, space_id, parent_id, name, sort";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Location> {
    Ok(Location {
        id: r.get(0)?,
        space_id: r.get(1)?,
        parent_id: r.get(2)?,
        name: r.get(3)?,
        sort: r.get(4)?,
    })
}

/// Checks that `parent_id` exists in `space_id` and is not `id` or one of its
/// descendants (no cycles).
fn check_parent(conn: &Connection, space_id: i64, id: Option<i64>, parent_id: i64) -> Result<()> {
    let parent = get(conn, parent_id)?;
    if parent.space_id != space_id {
        return Err(DbError::NotFound("parent location"));
    }
    if let Some(id) = id {
        let cycle: bool = conn.query_row(
            "WITH RECURSIVE up(id, parent_id) AS (
                 SELECT id, parent_id FROM locations WHERE id = ?1
                 UNION ALL
                 SELECT l.id, l.parent_id FROM locations l JOIN up ON l.id = up.parent_id
             )
             SELECT EXISTS (SELECT 1 FROM up WHERE id = ?2)",
            (parent_id, id),
            |r| r.get(0),
        )?;
        if cycle {
            return Err(DbError::Invalid(
                "a location cannot be inside itself".into(),
            ));
        }
    }
    Ok(())
}

pub fn create(
    conn: &Connection,
    space_id: i64,
    parent_id: Option<i64>,
    name: &str,
) -> Result<Location> {
    let name = required(name, "location name")?;
    if let Some(p) = parent_id {
        check_parent(conn, space_id, None, p)?;
    }
    conn.execute(
        "INSERT INTO locations (space_id, parent_id, name) VALUES (?1, ?2, ?3)",
        (space_id, parent_id, &name),
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Location> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM locations WHERE id = ?1"),
            [id],
            from_row,
        ),
        "location",
    )
}

/// All locations of a space, parents before children are not guaranteed;
/// ordered by sort then name.
pub fn list(conn: &Connection, space_id: i64) -> Result<Vec<Location>> {
    list_in(conn, &[space_id])
}

/// [`list`] for several spaces.
pub fn list_in(conn: &Connection, spaces: &[i64]) -> Result<Vec<Location>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM locations WHERE {} ORDER BY sort, name COLLATE NOCASE, id",
        crate::spaces::in_list("space_id", spaces)
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every location of every space, by id.
pub fn all(conn: &Connection) -> Result<Vec<Location>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM locations ORDER BY id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Renames and/or moves a location.
pub fn update(
    conn: &Connection,
    id: i64,
    parent_id: Option<i64>,
    name: &str,
    sort: i64,
) -> Result<Location> {
    let name = required(name, "location name")?;
    let current = get(conn, id)?;
    if let Some(p) = parent_id {
        check_parent(conn, current.space_id, Some(id), p)?;
    }
    conn.execute(
        &format!(
            "UPDATE locations SET parent_id = ?2, name = ?3, sort = ?4, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        (id, parent_id, &name, sort),
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM locations WHERE id = ?1", [id])?,
        "location",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    #[test]
    fn nesting_and_cycles() {
        let conn = crate::open_in_memory().unwrap();
        let house = create(&conn, HOME, None, "House").unwrap();
        let base = create(&conn, HOME, Some(house.id), "Basement").unwrap();
        let boiler = create(&conn, HOME, Some(base.id), "Boiler room").unwrap();
        assert_eq!(list(&conn, HOME).unwrap().len(), 3);

        // Moving House under its grandchild would create a cycle.
        assert!(matches!(
            update(&conn, house.id, Some(boiler.id), "House", 0),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            update(&conn, house.id, Some(house.id), "House", 0),
            Err(DbError::Invalid(_))
        ));
        let moved = update(&conn, boiler.id, Some(house.id), "Boiler", 1).unwrap();
        assert_eq!(moved.parent_id, Some(house.id));

        // Deleting a parent lifts its children to the top level.
        delete(&conn, house.id).unwrap();
        assert_eq!(get(&conn, base.id).unwrap().parent_id, None);
        assert!(matches!(get(&conn, house.id), Err(DbError::NotFound(_))));
        assert!(matches!(delete(&conn, house.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn parent_must_be_in_same_space() {
        let conn = crate::open_in_memory().unwrap();
        let other = crate::spaces::create(&conn, "Flat").unwrap();
        let p = create(&conn, other.id, None, "Kitchen").unwrap();
        assert!(create(&conn, HOME, Some(p.id), "Shelf").is_err());
    }
}
