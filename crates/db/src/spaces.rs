//! Spaces ("Home", "Holiday flat", ...). Space 1 is created by the first
//! migration and always exists.

use manualhive_core::domain::Role;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found, required};

/// The space every install starts with.
pub const DEFAULT_SPACE_ID: i64 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Space {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub sort: i64,
}

const COLS: &str = "id, name, slug, sort";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Space> {
    Ok(Space {
        id: r.get(0)?,
        name: r.get(1)?,
        slug: r.get(2)?,
        sort: r.get(3)?,
    })
}

/// Lowercase ASCII slug from a name ("Holiday flat" → "holiday-flat").
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() { "space".into() } else { out }
}

pub fn create(conn: &Connection, name: &str) -> Result<Space> {
    let name = required(name, "space name")?;
    let base = slugify(&name);
    let mut slug = base.clone();
    let mut n = 2;
    while conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM spaces WHERE slug = ?1)",
        [&slug],
        |r| r.get::<_, bool>(0),
    )? {
        slug = format!("{base}-{n}");
        n += 1;
    }
    conn.execute(
        "INSERT INTO spaces (name, slug) VALUES (?1, ?2)",
        (&name, &slug),
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Space> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM spaces WHERE id = ?1"),
            [id],
            from_row,
        ),
        "space",
    )
}

pub fn list(conn: &Connection) -> Result<Vec<Space>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM spaces ORDER BY sort, id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn rename(conn: &Connection, id: i64, name: &str) -> Result<Space> {
    let name = required(name, "space name")?;
    let n = conn.execute(
        &format!("UPDATE spaces SET name = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        (id, &name),
    )?;
    affected(n, "space")?;
    get(conn, id)
}

/// `column IN (a,b,…)` for a list of space ids (`0`, false, when empty).
/// Ids are integers, so the SQL cannot be injected.
pub fn in_list(column: &str, ids: &[i64]) -> String {
    if ids.is_empty() {
        return "0".into();
    }
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    format!("{column} IN ({list})")
}

/// The space listed first (lowest sort, then id): where new users and
/// the home network's guests start.
pub fn first(conn: &Connection) -> Result<i64> {
    found(
        conn.query_row("SELECT id FROM spaces ORDER BY sort, id LIMIT 1", [], |r| {
            r.get(0)
        }),
        "space",
    )
}

/// Puts the spaces in this order (`ids` must list every space once).
pub fn reorder(conn: &Connection, ids: &[i64]) -> Result<Vec<Space>> {
    let all = list(conn)?;
    let mut want: Vec<i64> = ids.to_vec();
    want.sort_unstable();
    want.dedup();
    let mut have: Vec<i64> = all.iter().map(|s| s.id).collect();
    have.sort_unstable();
    if want != have || ids.len() != all.len() {
        return Err(DbError::Invalid(
            "the order must list every space exactly once".into(),
        ));
    }
    for (i, id) in ids.iter().enumerate() {
        conn.execute(
            &format!("UPDATE spaces SET sort = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            (id, i64::try_from(i).unwrap_or(i64::MAX)),
        )?;
    }
    list(conn)
}

/// What a space holds (it can only be deleted when all are zero).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Contents {
    pub devices: i64,
    pub locations: i64,
    pub documents: i64,
    pub essentials: i64,
    pub labels: i64,
    pub nameplates: i64,
}

impl Contents {
    pub fn is_empty(&self) -> bool {
        *self == Contents::default()
    }
}

pub fn contents(conn: &Connection, id: i64) -> Result<Contents> {
    let n = |table: &str| -> Result<i64> {
        Ok(conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE space_id = ?1"),
            [id],
            |r| r.get(0),
        )?)
    };
    Ok(Contents {
        devices: n("devices")?,
        locations: n("locations")?,
        documents: n("documents")?,
        essentials: n("house_essentials")?,
        labels: n("labels")?,
        nameplates: n("nameplate_drafts")?,
    })
}

/// Deletes an empty space. Refused (conflict) while it holds anything or
/// when it is the only space.
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    get(conn, id)?;
    let c = contents(conn, id)?;
    if !c.is_empty() {
        return Err(DbError::Conflict(format!(
            "the space is not empty ({} devices, {} locations, {} documents, {} house \
             essentials, {} labels, {} nameplate photos): move or delete them first",
            c.devices, c.locations, c.documents, c.essentials, c.labels, c.nameplates
        )));
    }
    let count: i64 = conn.query_row("SELECT count(*) FROM spaces", [], |r| r.get(0))?;
    if count <= 1 {
        return Err(DbError::Conflict("the last space cannot be deleted".into()));
    }
    affected(
        conn.execute("DELETE FROM spaces WHERE id = ?1", [id])?,
        "space",
    )
}

/// A role inside a space: `editor` or `reader`.
pub fn check_member_role(role: Role) -> Result<Role> {
    match role {
        Role::Editor | Role::Reader => Ok(role),
        Role::Admin => Err(DbError::Invalid(
            "a space role is editor or reader (admins see every space)".into(),
        )),
    }
}

/// One user's membership of one space. `editor` means "as the user's own
/// role allows" (the default: a reader still only reads, and reads and
/// writes once promoted); `reader` limits the user to reading there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    pub space_id: i64,
    pub role: Role,
}

/// The spaces `user_id` is a member of (rows of `space_members`, in space
/// order); admins' rows matter only if they stop being admins.
pub fn memberships(conn: &Connection, user_id: i64) -> Result<Vec<Membership>> {
    let mut stmt = conn.prepare(
        "SELECT m.space_id, m.role FROM space_members m JOIN spaces s ON s.id = m.space_id
         WHERE m.user_id = ?1 ORDER BY s.sort, s.id",
    )?;
    let rows = stmt.query_map([user_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (space_id, role) = row?;
        out.push(Membership {
            space_id,
            role: role.parse().unwrap_or(Role::Reader),
        });
    }
    Ok(out)
}

/// Replaces a user's memberships.
pub fn set_memberships(conn: &Connection, user_id: i64, spaces: &[Membership]) -> Result<()> {
    for m in spaces {
        check_member_role(m.role)?;
        get(conn, m.space_id)?;
    }
    conn.execute("DELETE FROM space_members WHERE user_id = ?1", [user_id])?;
    for m in spaces {
        conn.execute(
            "INSERT INTO space_members (space_id, user_id, role) VALUES (?1, ?2, ?3)
             ON CONFLICT (space_id, user_id) DO UPDATE SET role = excluded.role",
            (m.space_id, user_id, m.role.as_str()),
        )?;
    }
    Ok(())
}

/// What a user may do in one space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub space_id: i64,
    /// `editor` or `reader`: the lower of the membership's role and the
    /// user's own (admins: editor everywhere).
    pub role: Role,
}

/// Every space `user_id` may see, in space order. Admins see every space
/// as editors; others their memberships, capped by their own role. User 0
/// (the home network's guest) sees the first space as a reader.
pub fn grants(conn: &Connection, user_id: i64) -> Result<Vec<Grant>> {
    if user_id == 0 {
        return Ok(vec![Grant {
            space_id: first(conn)?,
            role: Role::Reader,
        }]);
    }
    let role: Option<String> = conn
        .query_row("SELECT role FROM users WHERE id = ?1", [user_id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(role) = role.and_then(|r| r.parse::<Role>().ok()) else {
        return Ok(Vec::new());
    };
    if role == Role::Admin {
        return Ok(list(conn)?
            .into_iter()
            .map(|s| Grant {
                space_id: s.id,
                role: Role::Editor,
            })
            .collect());
    }
    Ok(memberships(conn, user_id)?
        .into_iter()
        .map(|m| Grant {
            space_id: m.space_id,
            role: if role == Role::Reader {
                Role::Reader
            } else {
                m.role
            },
        })
        .collect())
}

/// Whether `user_id` may see `space_id` (admin, or a member).
pub fn can_see(conn: &Connection, user_id: i64, space_id: i64) -> Result<bool> {
    Ok(grants(conn, user_id)?
        .iter()
        .any(|g| g.space_id == space_id))
}

/// A space's member (admins are listed by the caller, not here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub user_id: i64,
    pub role: Role,
}

/// The members of a space.
pub fn members(conn: &Connection, space_id: i64) -> Result<Vec<Member>> {
    let mut stmt = conn
        .prepare("SELECT user_id, role FROM space_members WHERE space_id = ?1 ORDER BY user_id")?;
    let rows = stmt.query_map([space_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (user_id, role) = row?;
        out.push(Member {
            user_id,
            role: role.parse().unwrap_or(Role::Reader),
        });
    }
    Ok(out)
}

/// The space of a device.
pub fn of_device(conn: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT space_id FROM devices WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?)
}

/// The space of a document.
pub fn of_document(conn: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT space_id FROM documents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?)
}

/// The space of a location.
pub fn of_location(conn: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT space_id FROM locations WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?)
}

/// What moving a device to another space did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Moved {
    /// Documents that moved along with it.
    pub documents: Vec<i64>,
}

/// Moves a device, its documents and its stickers to `space_id`. The
/// device leaves its location (locations belong to a space) unless
/// `location_id` (in the new space) is given. Refused (conflict) when one
/// of its documents is also linked to a device that stays behind: a
/// document lives in exactly one space. The search index follows through
/// the `search_queue` triggers.
pub fn move_device(
    conn: &Connection,
    device_id: i64,
    space_id: i64,
    location_id: Option<i64>,
) -> Result<Moved> {
    let device = crate::devices::get(conn, device_id)?;
    get(conn, space_id)?;
    if let Some(l) = location_id
        && of_location(conn, l)? != Some(space_id)
    {
        return Err(DbError::Invalid(
            "the location is not in the target space".into(),
        ));
    }
    if device.space_id == space_id {
        return Ok(Moved::default());
    }
    let mut stmt = conn.prepare(
        "SELECT dd.document_id,
                (SELECT v.name FROM device_documents o JOIN devices v ON v.id = o.device_id
                  WHERE o.document_id = dd.document_id AND o.device_id <> dd.device_id
                  LIMIT 1)
         FROM device_documents dd WHERE dd.device_id = ?1 ORDER BY dd.document_id",
    )?;
    let rows = stmt.query_map([device_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut documents = Vec::new();
    for row in rows {
        let (doc, shared_with) = row?;
        if let Some(other) = shared_with {
            return Err(DbError::Conflict(format!(
                "one of its documents is also used by \"{other}\": unlink it there first"
            )));
        }
        documents.push(doc);
    }
    conn.execute(
        &format!(
            "UPDATE devices SET space_id = ?2, location_id = ?3, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        (device_id, space_id, location_id),
    )?;
    for doc in &documents {
        conn.execute(
            &format!("UPDATE documents SET space_id = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            (doc, space_id),
        )?;
        // A house essential of the old space keeps its text but no longer
        // points into a document of another space.
        conn.execute(
            "UPDATE house_essentials SET document_id = NULL, page_no = NULL
             WHERE document_id = ?1 AND space_id <> ?2",
            (doc, space_id),
        )?;
    }
    // Its tasks keep their text but no longer point into a document that
    // stays behind; tasks of other devices lose their link to a document
    // that left.
    conn.execute(
        "UPDATE maintenance_tasks SET document_id = NULL, page_no = NULL
         WHERE device_id = ?1 AND document_id IN
               (SELECT id FROM documents WHERE space_id <> ?2)",
        (device_id, space_id),
    )?;
    conn.execute(
        "UPDATE maintenance_tasks SET document_id = NULL, page_no = NULL
         WHERE device_id <> ?1 AND document_id IN
               (SELECT document_id FROM device_documents WHERE device_id = ?1)",
        [device_id],
    )?;
    conn.execute(
        &format!("UPDATE labels SET space_id = ?2, updated_at = {NOW_MS} WHERE device_id = ?1"),
        (device_id, space_id),
    )?;
    // Stickers of pinned pages of this device move too.
    conn.execute(
        &format!(
            "UPDATE labels SET space_id = ?2, updated_at = {NOW_MS}
             WHERE pinned_page_id IN (SELECT id FROM pinned_pages WHERE device_id = ?1)"
        ),
        (device_id, space_id),
    )?;
    Ok(Moved { documents })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("Holiday flat"), "holiday-flat");
        assert_eq!(slugify("  Werkstatt / Garage "), "werkstatt-garage");
        assert_eq!(slugify("€€"), "space");
    }

    #[test]
    fn default_space_and_unique_slugs() {
        let conn = crate::open_in_memory().unwrap();
        let all = list(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, DEFAULT_SPACE_ID);
        assert_eq!(all[0].slug, "home");
        let s = create(&conn, "Home").unwrap();
        assert_eq!(s.slug, "home-2");
        assert_eq!(rename(&conn, s.id, "Flat").unwrap().name, "Flat");
        assert!(create(&conn, "  ").is_err());
    }
}
