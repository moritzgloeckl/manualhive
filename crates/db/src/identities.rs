//! OIDC accounts linked to users, by (issuer, subject).

use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::{DbError, Result, affected, now_ms, optional};

/// A linked OIDC account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub id: i64,
    pub user_id: i64,
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

const COLS: &str = "id, user_id, issuer, subject, email, created_at, last_used_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Identity> {
    Ok(Identity {
        id: r.get(0)?,
        user_id: r.get(1)?,
        issuer: r.get(2)?,
        subject: r.get(3)?,
        email: r.get(4)?,
        created_at: r.get(5)?,
        last_used_at: r.get(6)?,
    })
}

/// The identity for (issuer, subject), if linked.
pub fn find(conn: &Connection, issuer: &str, subject: &str) -> Result<Option<Identity>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM oidc_identities WHERE issuer = ?1 AND subject = ?2"),
        params![issuer, subject],
        from_row,
    ))
}

/// Links (issuer, subject) to a user. Already linked (to anyone) is
/// [`DbError::Conflict`].
pub fn link(
    conn: &Connection,
    user_id: i64,
    issuer: &str,
    subject: &str,
    email: Option<&str>,
) -> Result<Identity> {
    let res = conn.execute(
        "INSERT INTO oidc_identities (user_id, issuer, subject, email, last_used_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![user_id, issuer, subject, email, now_ms()],
    );
    match res {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            return Err(DbError::Conflict(
                "this sign-in is already linked to an account".into(),
            ));
        }
        other => other?,
    };
    let id = conn.last_insert_rowid();
    Ok(conn.query_row(
        &format!("SELECT {COLS} FROM oidc_identities WHERE id = ?1"),
        [id],
        from_row,
    )?)
}

/// Records a sign-in (time and the e-mail address the provider reported).
pub fn touch(conn: &Connection, id: i64, email: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE oidc_identities SET last_used_at = ?2, email = ?3 WHERE id = ?1",
        params![id, now_ms(), email],
    )?;
    Ok(())
}

/// The identities of a user, newest first.
pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<Identity>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM oidc_identities WHERE user_id = ?1 ORDER BY id DESC"
    ))?;
    let rows = stmt.query_map([user_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Unlinks one of the user's identities.
pub fn delete(conn: &Connection, user_id: i64, id: i64) -> Result<()> {
    affected(
        conn.execute(
            "DELETE FROM oidc_identities WHERE id = ?1 AND user_id = ?2",
            [id, user_id],
        )?,
        "sign-in",
    )
}

/// Number of identities of `user_id` from `issuer`.
pub fn count_for(conn: &Connection, user_id: i64, issuer: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM oidc_identities WHERE user_id = ?1 AND issuer = ?2",
        params![user_id, issuer],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users;
    use manualhive_core::domain::Role;

    #[test]
    fn link_find_unlink() {
        let conn = crate::open_in_memory().unwrap();
        let a = users::create(&conn, "a", None, "h", Role::Admin).unwrap();
        let b = users::create(&conn, "b", None, "h", Role::Reader).unwrap();
        let i = link(&conn, a.id, "https://id.example", "sub-1", None).unwrap();
        assert_eq!(
            find(&conn, "https://id.example", "sub-1").unwrap(),
            Some(i.clone())
        );
        assert!(
            find(&conn, "https://id.example", "sub-2")
                .unwrap()
                .is_none()
        );
        assert!(
            find(&conn, "https://other.example", "sub-1")
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            link(&conn, b.id, "https://id.example", "sub-1", None),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(count_for(&conn, a.id, "https://id.example").unwrap(), 1);
        assert!(matches!(
            delete(&conn, b.id, i.id),
            Err(DbError::NotFound(_))
        ));
        delete(&conn, a.id, i.id).unwrap();
        assert!(for_user(&conn, a.id).unwrap().is_empty());
    }
}
