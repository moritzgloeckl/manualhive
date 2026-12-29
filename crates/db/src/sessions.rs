//! Login sessions. Only a hash of the session secret is stored (the caller
//! hashes; see the server's `auth` module), so a leaked database does not leak
//! usable cookies.

use manualhive_core::domain::Role;
use rusqlite::{Connection, params};

use crate::Enum;
use crate::users::{self, User};
use crate::{Result, now_ms, optional};

/// A live session joined with its (enabled) user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionUser {
    pub session_id: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    /// How the session was started (`password`, `oidc`, `passkey`,
    /// `reader_device`).
    pub method: String,
    /// The highest role the session acts with (reader-device sessions:
    /// reader), whatever the user's role is.
    pub role_cap: Option<Role>,
    /// The session's own sliding lifetime (ms), when not the default.
    pub ttl_ms: Option<i64>,
    pub user: User,
}

/// How a session is started (see [`create_with`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewSession<'a> {
    pub user_id: i64,
    pub expires_at: i64,
    pub user_agent: Option<&'a str>,
    /// `password`, `oidc`, `passkey` or `reader_device`.
    pub method: &'a str,
    pub role_cap: Option<Role>,
    pub ttl_ms: Option<i64>,
}

/// Stores a new session (with its sign-in method, role cap and lifetime);
/// returns its row id.
pub fn create_with(conn: &Connection, token_hash: &str, s: &NewSession<'_>) -> Result<i64> {
    let ua = s
        .user_agent
        .map(|u| u.chars().take(256).collect::<String>());
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, expires_at, user_agent, method, role_cap, ttl_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            token_hash,
            s.user_id,
            s.expires_at,
            ua,
            s.method,
            s.role_cap.map(Role::as_str),
            s.ttl_ms
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Stores a new session; returns its row id.
pub fn create(
    conn: &Connection,
    token_hash: &str,
    user_id: i64,
    expires_at: i64,
    user_agent: Option<&str>,
) -> Result<i64> {
    let ua = user_agent.map(|u| u.chars().take(256).collect::<String>());
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, expires_at, user_agent) VALUES (?1, ?2, ?3, ?4)",
        params![token_hash, user_id, expires_at, ua],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The unexpired session with this hash whose user is enabled.
pub fn find_valid(conn: &Connection, token_hash: &str) -> Result<Option<SessionUser>> {
    let found = optional(conn.query_row(
        "SELECT s.id, s.last_seen_at, s.expires_at, s.user_id, s.method, s.role_cap, s.ttl_ms
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.disabled = 0",
        params![token_hash, now_ms()],
        |r| {
            Ok((
                (
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ),
                (
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<Enum<Role>>>(5)?.map(|e| e.0),
                    r.get::<_, Option<i64>>(6)?,
                ),
            ))
        },
    ))?;
    let Some(((session_id, last_seen_at, expires_at, user_id), (method, role_cap, ttl_ms))) = found
    else {
        return Ok(None);
    };
    Ok(Some(SessionUser {
        session_id,
        last_seen_at,
        expires_at,
        method,
        role_cap,
        ttl_ms,
        user: users::get(conn, user_id)?,
    }))
}

/// Records activity and slides the expiry forward.
pub fn touch(conn: &Connection, session_id: i64, expires_at: i64) -> Result<()> {
    conn.execute(
        "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3 WHERE id = ?1",
        params![session_id, now_ms(), expires_at],
    )?;
    Ok(())
}

/// Deletes one session (logout); returns whether it existed.
pub fn delete(conn: &Connection, session_id: i64) -> Result<bool> {
    Ok(conn.execute("DELETE FROM sessions WHERE id = ?1", [session_id])? == 1)
}

/// Deletes the session with this token hash (logout); returns whether it existed.
pub fn delete_by_token_hash(conn: &Connection, token_hash: &str) -> Result<bool> {
    Ok(conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])? == 1)
}

/// Deletes every session of everyone (after a restore); returns how many.
pub fn delete_all(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM sessions", [])?)
}

/// Deletes every session of a user (password change, disabling); returns how many.
pub fn delete_for_user(conn: &Connection, user_id: i64) -> Result<usize> {
    Ok(conn.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?)
}

/// Deletes every session of a user except `keep` (own password change);
/// returns how many.
pub fn delete_others(conn: &Connection, user_id: i64, keep: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM sessions WHERE user_id = ?1 AND id <> ?2",
        [user_id, keep],
    )?)
}

/// Deletes the sessions a passkey-less reader device could still use:
/// every reader-device session of the user (when a reader-device passkey
/// is deleted). Returns how many.
pub fn delete_reader_devices(conn: &Connection, user_id: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM sessions WHERE user_id = ?1 AND method = 'reader_device'",
        [user_id],
    )?)
}

/// Deletes expired sessions; returns how many.
pub fn purge_expired(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now_ms()])?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users::UserUpdate;
    use manualhive_core::domain::Role;

    #[test]
    fn lifecycle() {
        let conn = crate::open_in_memory().unwrap();
        let u = users::create(&conn, "a", None, "h", Role::Admin).unwrap();
        let r = users::create(&conn, "r", None, "h", Role::Reader).unwrap();
        let later = now_ms() + 60_000;
        let id = create(&conn, "hash1", u.id, later, Some("test")).unwrap();
        let s = find_valid(&conn, "hash1").unwrap().unwrap();
        assert_eq!((s.session_id, s.user.id), (id, u.id));
        assert!(find_valid(&conn, "other").unwrap().is_none());

        // Expired sessions are invisible and purged.
        create(&conn, "old", u.id, now_ms() - 1, None).unwrap();
        assert!(find_valid(&conn, "old").unwrap().is_none());
        assert_eq!(purge_expired(&conn).unwrap(), 1);

        // Disabled users have no valid sessions.
        create(&conn, "hash2", r.id, later, None).unwrap();
        let off = UserUpdate {
            disabled: Some(true),
            ..Default::default()
        };
        users::update(&conn, r.id, &off).unwrap();
        assert!(find_valid(&conn, "hash2").unwrap().is_none());
        assert_eq!(delete_for_user(&conn, r.id).unwrap(), 1);

        touch(&conn, id, later + 1).unwrap();
        assert_eq!(
            find_valid(&conn, "hash1").unwrap().unwrap().expires_at,
            later + 1
        );
        assert!(delete(&conn, id).unwrap());
        create(&conn, "hash3", u.id, later, None).unwrap();
        assert!(delete_by_token_hash(&conn, "hash3").unwrap());
        assert!(!delete_by_token_hash(&conn, "hash3").unwrap());
        assert!(find_valid(&conn, "hash1").unwrap().is_none());
    }
}
