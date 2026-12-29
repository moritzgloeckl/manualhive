//! Registered passkeys. The relying-party record (public key,
//! signature counter, flags) is stored as JSON produced by the server; this
//! module does not interpret it.

use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::{DbError, Result, affected, now_ms, optional};

/// Longest accepted passkey name (characters).
pub const MAX_NAME_LEN: usize = 80;

/// A passkey as listed to its owner (without the credential record).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasskeyInfo {
    pub id: i64,
    pub name: String,
    /// Signing in with it starts a long-lived, read-only device session.
    pub reader_device: bool,
    /// The relying party (host of the public address) it belongs to.
    pub rp_id: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// A stored passkey with its credential record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPasskey {
    pub info: PasskeyInfo,
    pub user_id: i64,
    pub credential_id: String,
    pub credential: String,
}

const COLS: &str = "id, name, reader_device, created_at, last_used_at, user_id, credential_id, \
                    credential, rp_id";

fn from_row(r: &Row<'_>) -> rusqlite::Result<StoredPasskey> {
    Ok(StoredPasskey {
        info: PasskeyInfo {
            id: r.get(0)?,
            name: r.get(1)?,
            reader_device: r.get(2)?,
            rp_id: r.get(8)?,
            created_at: r.get(3)?,
            last_used_at: r.get(4)?,
        },
        user_id: r.get(5)?,
        credential_id: r.get(6)?,
        credential: r.get(7)?,
    })
}

/// Trims and checks a passkey name (1..=[`MAX_NAME_LEN`] characters, no
/// control characters).
pub fn validate_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(DbError::Invalid("the passkey needs a name".into()));
    }
    if n.chars().count() > MAX_NAME_LEN {
        return Err(DbError::Invalid(format!(
            "the passkey name must be at most {MAX_NAME_LEN} characters"
        )));
    }
    if n.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "the passkey name must not contain control characters".into(),
        ));
    }
    Ok(n.to_owned())
}

/// Stores a new passkey. A credential id that is already registered (to
/// anyone) is [`DbError::Conflict`].
pub fn create(
    conn: &Connection,
    user_id: i64,
    name: &str,
    credential_id: &str,
    credential: &str,
    reader_device: bool,
    rp_id: &str,
) -> Result<PasskeyInfo> {
    let name = validate_name(name)?;
    let res = conn.execute(
        "INSERT INTO passkeys (user_id, credential_id, name, credential, reader_device, rp_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            user_id,
            credential_id,
            name,
            credential,
            reader_device,
            rp_id
        ],
    );
    match res {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            return Err(DbError::Conflict(
                "this passkey is already registered".into(),
            ));
        }
        other => other?,
    };
    Ok(get(conn, conn.last_insert_rowid())?.info)
}

fn get(conn: &Connection, id: i64) -> Result<StoredPasskey> {
    crate::found(
        conn.query_row(
            &format!("SELECT {COLS} FROM passkeys WHERE id = ?1"),
            [id],
            from_row,
        ),
        "passkey",
    )
}

/// The passkey with this credential id.
pub fn by_credential_id(conn: &Connection, credential_id: &str) -> Result<Option<StoredPasskey>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM passkeys WHERE credential_id = ?1"),
        [credential_id],
        from_row,
    ))
}

/// The user's passkeys with their credential records, oldest first.
pub fn stored_for_user(conn: &Connection, user_id: i64) -> Result<Vec<StoredPasskey>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM passkeys WHERE user_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt.query_map([user_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The user's passkeys, oldest first.
pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<PasskeyInfo>> {
    Ok(stored_for_user(conn, user_id)?
        .into_iter()
        .map(|p| p.info)
        .collect())
}

/// Number of the user's passkeys registered for the relying party `rp_id`
/// (the ones that can still sign in).
pub fn count_for_rp(conn: &Connection, user_id: i64, rp_id: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM passkeys WHERE user_id = ?1 AND rp_id = ?2",
        params![user_id, rp_id],
        |r| r.get(0),
    )?)
}

/// Records a sign-in: the updated credential record (signature counter)
/// and the time.
pub fn record_use(conn: &Connection, id: i64, credential: &str) -> Result<()> {
    conn.execute(
        "UPDATE passkeys SET credential = ?2, last_used_at = ?3 WHERE id = ?1",
        params![id, credential, now_ms()],
    )?;
    Ok(())
}

/// Renames one of the user's passkeys.
pub fn rename(conn: &Connection, user_id: i64, id: i64, name: &str) -> Result<PasskeyInfo> {
    let name = validate_name(name)?;
    affected(
        conn.execute(
            "UPDATE passkeys SET name = ?3 WHERE id = ?1 AND user_id = ?2",
            params![id, user_id, name],
        )?,
        "passkey",
    )?;
    Ok(get(conn, id)?.info)
}

/// Deletes one of the user's passkeys; returns it.
pub fn delete(conn: &Connection, user_id: i64, id: i64) -> Result<PasskeyInfo> {
    let found = get(conn, id).ok().filter(|p| p.user_id == user_id);
    let Some(p) = found else {
        return Err(DbError::NotFound("passkey"));
    };
    conn.execute("DELETE FROM passkeys WHERE id = ?1", [id])?;
    Ok(p.info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users;
    use manualhive_core::domain::Role;

    #[test]
    fn lifecycle() {
        let conn = crate::open_in_memory().unwrap();
        let a = users::create(&conn, "a", None, "h", Role::Admin).unwrap();
        let b = users::create(&conn, "b", None, "h", Role::Reader).unwrap();
        let p = create(&conn, a.id, " Phone ", "cred-1", "{}", false, "h.example").unwrap();
        assert_eq!(p.name, "Phone");
        assert!(matches!(
            create(&conn, b.id, "x", "cred-1", "{}", false, "h.example"),
            Err(DbError::Conflict(_))
        ));
        assert!(matches!(
            create(&conn, a.id, " ", "cred-2", "{}", false, "h.example"),
            Err(DbError::Invalid(_))
        ));
        let t = create(
            &conn,
            a.id,
            "Kitchen tablet",
            "cred-2",
            "{}",
            true,
            "h.example",
        )
        .unwrap();
        assert!(t.reader_device);
        assert_eq!(for_user(&conn, a.id).unwrap().len(), 2);
        assert_eq!(count_for_rp(&conn, a.id, "h.example").unwrap(), 2);
        assert_eq!(count_for_rp(&conn, a.id, "other.example").unwrap(), 0);
        record_use(&conn, p.id, "{\"counter\":3}").unwrap();
        let s = by_credential_id(&conn, "cred-1").unwrap().unwrap();
        assert_eq!(s.credential, "{\"counter\":3}");
        assert!(s.info.last_used_at.is_some());
        assert_eq!(rename(&conn, a.id, p.id, "Laptop").unwrap().name, "Laptop");
        assert!(matches!(
            rename(&conn, b.id, p.id, "x"),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            delete(&conn, b.id, p.id),
            Err(DbError::NotFound(_))
        ));
        delete(&conn, a.id, p.id).unwrap();
        assert_eq!(for_user(&conn, a.id).unwrap(), vec![t]);
    }
}
