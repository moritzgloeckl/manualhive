//! Per-user favorites (a device or a document) and recently viewed items.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found};

/// What a favorite or recent entry points at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Target {
    pub device_id: Option<i64>,
    pub document_id: Option<i64>,
    /// Only for recents of a document page (1-based).
    pub page_no: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Favorite {
    pub id: i64,
    pub device_id: Option<i64>,
    pub document_id: Option<i64>,
    pub sort: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recent {
    pub id: i64,
    pub device_id: Option<i64>,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    pub viewed_at: i64,
}

/// Most recents kept per user; older ones are pruned on each visit.
pub const MAX_RECENTS: i64 = 50;

fn fav_row(r: &Row<'_>) -> rusqlite::Result<Favorite> {
    Ok(Favorite {
        id: r.get(0)?,
        device_id: r.get(1)?,
        document_id: r.get(2)?,
        sort: r.get(3)?,
        created_at: r.get(4)?,
    })
}

fn recent_row(r: &Row<'_>) -> rusqlite::Result<Recent> {
    Ok(Recent {
        id: r.get(0)?,
        device_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        viewed_at: r.get(4)?,
    })
}

/// Checks that the referenced device/document exist.
fn check_refs(conn: &Connection, t: &Target) -> Result<()> {
    if let Some(d) = t.device_id {
        crate::devices::get(conn, d)?;
    }
    if let Some(d) = t.document_id {
        crate::documents::get(conn, d)?;
    }
    Ok(())
}

/// Adds a favorite (exactly one of device/document; idempotent).
pub fn add_favorite(conn: &Connection, user_id: i64, t: &Target) -> Result<Favorite> {
    if t.device_id.is_some() == t.document_id.is_some() {
        return Err(DbError::Invalid(
            "a favorite is either a device_id or a document_id".into(),
        ));
    }
    if t.page_no.is_some() {
        return Err(DbError::Invalid("favorites do not take a page_no".into()));
    }
    check_refs(conn, t)?;
    conn.execute(
        "INSERT INTO favorites (user_id, device_id, document_id, sort)
         VALUES (?1, ?2, ?3, (SELECT ifnull(max(sort), 0) + 1 FROM favorites WHERE user_id = ?1))
         ON CONFLICT DO NOTHING",
        (user_id, t.device_id, t.document_id),
    )?;
    found(
        conn.query_row(
            "SELECT id, device_id, document_id, sort, created_at FROM favorites
             WHERE user_id = ?1 AND device_id IS ?2 AND document_id IS ?3",
            (user_id, t.device_id, t.document_id),
            fav_row,
        ),
        "favorite",
    )
}

pub fn list_favorites(conn: &Connection, user_id: i64) -> Result<Vec<Favorite>> {
    let mut stmt = conn.prepare(
        "SELECT id, device_id, document_id, sort, created_at FROM favorites
         WHERE user_id = ?1 ORDER BY sort, id",
    )?;
    let rows = stmt.query_map([user_id], fav_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Removes one of the user's favorites.
pub fn remove_favorite(conn: &Connection, user_id: i64, id: i64) -> Result<()> {
    affected(
        conn.execute(
            "DELETE FROM favorites WHERE id = ?1 AND user_id = ?2",
            (id, user_id),
        )?,
        "favorite",
    )
}

/// Records a visit (bumps `viewed_at` of an existing entry) and prunes the
/// user's list to [`MAX_RECENTS`].
pub fn record_recent(conn: &Connection, user_id: i64, t: &Target) -> Result<Recent> {
    if t.device_id.is_none() && t.document_id.is_none() {
        return Err(DbError::Invalid(
            "a recent needs a device_id or a document_id".into(),
        ));
    }
    match t.page_no {
        Some(_) if t.document_id.is_none() => {
            return Err(DbError::Invalid("page_no needs a document_id".into()));
        }
        Some(p) if p < 1 => return Err(DbError::Invalid("page_no must be >= 1".into())),
        _ => {}
    }
    check_refs(conn, t)?;
    conn.execute(
        &format!(
            "INSERT INTO recents (user_id, device_id, document_id, page_no) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id, ifnull(device_id, 0), ifnull(document_id, 0), ifnull(page_no, 0))
             DO UPDATE SET viewed_at = {NOW_MS}"
        ),
        (user_id, t.device_id, t.document_id, t.page_no),
    )?;
    conn.execute(
        "DELETE FROM recents WHERE user_id = ?1 AND id NOT IN (
             SELECT id FROM recents WHERE user_id = ?1
             ORDER BY viewed_at DESC, id DESC LIMIT ?2)",
        (user_id, MAX_RECENTS),
    )?;
    found(
        conn.query_row(
            "SELECT id, device_id, document_id, page_no, viewed_at FROM recents
             WHERE user_id = ?1 AND device_id IS ?2 AND document_id IS ?3 AND page_no IS ?4",
            (user_id, t.device_id, t.document_id, t.page_no),
            recent_row,
        ),
        "recent",
    )
}

/// The user's recents, newest first.
pub fn list_recents(conn: &Connection, user_id: i64, limit: i64) -> Result<Vec<Recent>> {
    let mut stmt = conn.prepare(
        "SELECT id, device_id, document_id, page_no, viewed_at FROM recents
         WHERE user_id = ?1 ORDER BY viewed_at DESC, id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map((user_id, limit.clamp(0, MAX_RECENTS)), recent_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::Role;

    fn setup() -> (Connection, i64, i64) {
        let conn = crate::open_in_memory().unwrap();
        let user = crate::users::create(&conn, "anna", None, "x", Role::Reader).unwrap();
        let dev = crate::devices::create(
            &conn,
            HOME,
            &crate::devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap();
        (conn, user.id, dev.id)
    }

    #[test]
    fn favorites_are_idempotent_and_per_user() {
        let (conn, user, dev) = setup();
        let t = Target {
            device_id: Some(dev),
            ..Default::default()
        };
        let a = add_favorite(&conn, user, &t).unwrap();
        let b = add_favorite(&conn, user, &t).unwrap();
        assert_eq!(a, b);
        assert_eq!(list_favorites(&conn, user).unwrap(), vec![a.clone()]);
        assert!(matches!(
            add_favorite(&conn, user, &Target::default()),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            add_favorite(
                &conn,
                user,
                &Target {
                    device_id: Some(999),
                    ..Default::default()
                }
            ),
            Err(DbError::NotFound(_))
        ));
        let other = crate::users::create(&conn, "ben", None, "x", Role::Reader).unwrap();
        assert!(matches!(
            remove_favorite(&conn, other.id, a.id),
            Err(DbError::NotFound(_))
        ));
        remove_favorite(&conn, user, a.id).unwrap();
        assert!(list_favorites(&conn, user).unwrap().is_empty());
    }

    #[test]
    fn recents_bump_and_prune() {
        let (conn, user, dev) = setup();
        let t = Target {
            device_id: Some(dev),
            ..Default::default()
        };
        let first = record_recent(&conn, user, &t).unwrap();
        let again = record_recent(&conn, user, &t).unwrap();
        assert_eq!(first.id, again.id);
        assert!(again.viewed_at >= first.viewed_at);
        assert!(matches!(
            record_recent(
                &conn,
                user,
                &Target {
                    device_id: Some(dev),
                    page_no: Some(1),
                    ..Default::default()
                }
            ),
            Err(DbError::Invalid(_))
        ));
        for i in 0..60 {
            crate::devices::create(
                &conn,
                HOME,
                &crate::devices::DeviceInput {
                    name: format!("D{i}"),
                    ..Default::default()
                },
            )
            .and_then(|d| {
                record_recent(
                    &conn,
                    user,
                    &Target {
                        device_id: Some(d.id),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        }
        assert_eq!(
            list_recents(&conn, user, 1000).unwrap().len(),
            MAX_RECENTS as usize
        );
        assert_eq!(list_recents(&conn, user, 3).unwrap().len(), 3);
    }
}
