//! Household users. Passwords are stored as PHC strings produced by the caller
//! (argon2id, see the server's `auth` module); this module never sees plaintext.

use manualhive_core::domain::Role;
use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::{DbError, Enum, NOW_MS, Result, affected, found, opt_trim, optional};

/// Longest accepted username (characters).
pub const MAX_USERNAME_LEN: usize = 64;

/// A user without credentials (safe to serialize to clients).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub role: Role,
    pub disabled: bool,
    /// "My language only": search shows only pages in this language (ISO
    /// 639-1); `None` shows every language.
    pub language_only: Option<String>,
    /// Optional e-mail address (OIDC sign-ins may be linked by a verified
    /// e-mail address when an admin allows it).
    pub email: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str =
    "id, username, display_name, role, disabled, created_at, updated_at, language_only, email";
/// Number of columns in [`COLS`] (extra selected columns follow).
const NCOLS: usize = 9;

fn from_row(r: &Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        role: r.get::<_, Enum<Role>>(3)?.0,
        disabled: r.get(4)?,
        language_only: r.get(7)?,
        email: r.get(8)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

/// Trims and validates a username: 1..=64 characters, no control characters,
/// no surrounding whitespace.
pub fn validate_username(username: &str) -> Result<String> {
    let u = username.trim();
    if u.is_empty() {
        return Err(DbError::Invalid("username must not be empty".into()));
    }
    if u.chars().count() > MAX_USERNAME_LEN {
        return Err(DbError::Invalid(format!(
            "username must be at most {MAX_USERNAME_LEN} characters"
        )));
    }
    if u.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "username must not contain control characters".into(),
        ));
    }
    Ok(u.to_owned())
}

/// Creates a user. A username that already exists (case-insensitive) is
/// [`DbError::Conflict`].
pub fn create(
    conn: &Connection,
    username: &str,
    display_name: Option<&str>,
    password_hash: &str,
    role: Role,
) -> Result<User> {
    let username = validate_username(username)?;
    let res = conn.execute(
        "INSERT INTO users (username, display_name, password_hash, role) VALUES (?1, ?2, ?3, ?4)",
        params![
            username,
            opt_trim(display_name),
            password_hash,
            role.as_str()
        ],
    );
    match res {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            return Err(DbError::Conflict(format!(
                "username {username:?} is already taken"
            )));
        }
        other => other?,
    };
    get(conn, conn.last_insert_rowid())
}

/// Creates a user without a password (signs in through OIDC, a passkey or
/// the trusted header). A taken username is [`DbError::Conflict`].
pub fn create_external(
    conn: &Connection,
    username: &str,
    display_name: Option<&str>,
    role: Role,
) -> Result<User> {
    let username = validate_username(username)?;
    let res = conn.execute(
        "INSERT INTO users (username, display_name, password_hash, role) VALUES (?1, ?2, NULL, ?3)",
        params![username, opt_trim(display_name), role.as_str()],
    );
    match res {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            return Err(DbError::Conflict(format!(
                "username {username:?} is already taken"
            )));
        }
        other => other?,
    };
    get(conn, conn.last_insert_rowid())
}

/// Longest accepted e-mail address.
pub const MAX_EMAIL_LEN: usize = 254;

/// Trims and checks an e-mail address (`local@domain`, no spaces or
/// control characters, at most [`MAX_EMAIL_LEN`] bytes).
pub fn validate_email(email: &str) -> Result<String> {
    let e = email.trim();
    let ok = e.len() <= MAX_EMAIL_LEN
        && !e.chars().any(|c| c.is_control() || c.is_whitespace())
        && e.split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@'));
    if !ok {
        return Err(DbError::Invalid(format!("{e:?} is not an e-mail address")));
    }
    Ok(e.to_owned())
}

/// Sets (or with `None`/empty clears) the user's e-mail address. An address
/// another user has (case-insensitive) is [`DbError::Conflict`].
pub fn set_email(conn: &Connection, id: i64, email: Option<&str>) -> Result<User> {
    let email = match email.map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => Some(validate_email(e)?),
        None => None,
    };
    let res = conn.execute(
        &format!("UPDATE users SET email = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        params![id, email],
    );
    match res {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            return Err(DbError::Conflict(
                "another user already has this e-mail address".into(),
            ));
        }
        other => affected(other?, "user")?,
    };
    get(conn, id)
}

/// The user with this e-mail address (case-insensitive).
pub fn by_email(conn: &Connection, email: &str) -> Result<Option<User>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM users WHERE email = ?1 COLLATE NOCASE"),
        [email.trim()],
        from_row,
    ))
}

/// The user with this username (case-insensitive).
pub fn by_username(conn: &Connection, username: &str) -> Result<Option<User>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM users WHERE username = ?1"),
        [username.trim()],
        from_row,
    ))
}

/// Whether the user has a password (can use password sign-in at all).
pub fn has_password(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT password_hash IS NOT NULL FROM users WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?)
}

/// The user's passkey handle, created (`new_id()`) on first use.
pub fn webauthn_id(conn: &Connection, id: i64, new_id: impl FnOnce() -> String) -> Result<String> {
    let current: Option<String> = found(
        conn.query_row("SELECT webauthn_id FROM users WHERE id = ?1", [id], |r| {
            r.get(0)
        }),
        "user",
    )?;
    if let Some(h) = current {
        return Ok(h);
    }
    let handle = new_id();
    conn.execute(
        "UPDATE users SET webauthn_id = ?2 WHERE id = ?1 AND webauthn_id IS NULL",
        params![id, handle],
    )?;
    found(
        conn.query_row("SELECT webauthn_id FROM users WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        }),
        "user",
    )
}

/// The user with this passkey handle.
pub fn by_webauthn_id(conn: &Connection, handle: &str) -> Result<Option<User>> {
    optional(conn.query_row(
        &format!("SELECT {COLS} FROM users WHERE webauthn_id = ?1"),
        [handle],
        from_row,
    ))
}

pub fn get(conn: &Connection, id: i64) -> Result<User> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM users WHERE id = ?1"),
            [id],
            from_row,
        ),
        "user",
    )
}

/// The user and its password hash (if any) for a login attempt; the username
/// match is case-insensitive.
pub fn get_credentials(
    conn: &Connection,
    username: &str,
) -> Result<Option<(User, Option<String>)>> {
    optional(conn.query_row(
        &format!("SELECT {COLS}, password_hash FROM users WHERE username = ?1"),
        [username.trim()],
        |r| Ok((from_row(r)?, r.get(NCOLS)?)),
    ))
}

pub fn list(conn: &Connection) -> Result<Vec<User>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM users ORDER BY username COLLATE NOCASE"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?)
}

/// Number of enabled admins.
pub fn count_active_admins(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM users WHERE role = 'admin' AND disabled = 0",
        [],
        |r| r.get(0),
    )?)
}

/// Partial update; `None` fields are left unchanged. `display_name: Some(None)`
/// (or an empty string) clears it.
#[derive(Debug, Clone, Default)]
pub struct UserUpdate<'a> {
    pub display_name: Option<Option<&'a str>>,
    pub role: Option<Role>,
    pub disabled: Option<bool>,
    pub password_hash: Option<&'a str>,
}

/// Applies `update`. Refuses (with [`DbError::Conflict`]) any change that would
/// leave the household without an enabled admin. Callers should run this inside
/// a transaction so the check and the write are atomic.
pub fn update(conn: &Connection, id: i64, update: &UserUpdate<'_>) -> Result<User> {
    let current = get(conn, id)?;
    let loses_admin = current.role == Role::Admin
        && !current.disabled
        && (update.role.is_some_and(|r| r != Role::Admin) || update.disabled == Some(true));
    if loses_admin && count_active_admins(conn)? <= 1 {
        return Err(DbError::Conflict(
            "the last admin cannot be demoted or disabled".into(),
        ));
    }
    if let Some(name) = update.display_name {
        conn.execute(
            "UPDATE users SET display_name = ?2 WHERE id = ?1",
            params![id, opt_trim(name)],
        )?;
    }
    if let Some(role) = update.role {
        conn.execute(
            "UPDATE users SET role = ?2 WHERE id = ?1",
            params![id, role.as_str()],
        )?;
    }
    if let Some(disabled) = update.disabled {
        conn.execute(
            "UPDATE users SET disabled = ?2 WHERE id = ?1",
            params![id, disabled],
        )?;
    }
    if let Some(hash) = update.password_hash {
        conn.execute(
            "UPDATE users SET password_hash = ?2 WHERE id = ?1",
            params![id, hash],
        )?;
    }
    conn.execute(
        &format!("UPDATE users SET updated_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    get(conn, id)
}

/// Sets (or with `None` clears) the user's "My language only" preference.
/// The caller validates the code (a household language, ISO 639-1).
pub fn set_language_only(conn: &Connection, id: i64, lang: Option<&str>) -> Result<User> {
    affected(
        conn.execute(
            &format!("UPDATE users SET language_only = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
            params![id, lang],
        )?,
        "user",
    )?;
    get(conn, id)
}

/// Clears every "My language only" preference that is not one of `keep`
/// (the household languages as page codes, ISO 639-1): an admin removed that
/// language, so search must not keep filtering by it. Returns how many
/// users were changed.
pub fn clear_language_only_except(conn: &Connection, keep: &[String]) -> Result<usize> {
    let keep = serde_json::to_string(keep)?;
    Ok(conn.execute(
        &format!(
            "UPDATE users SET language_only = NULL, updated_at = {NOW_MS}
              WHERE language_only IS NOT NULL
                AND language_only NOT IN (SELECT value FROM json_each(?1))"
        ),
        [keep],
    )?)
}

/// Deletes a user (sessions and API tokens cascade). Deleting the last enabled
/// admin is [`DbError::Conflict`].
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    let current = get(conn, id)?;
    if current.role == Role::Admin && !current.disabled && count_active_admins(conn)? <= 1 {
        return Err(DbError::Conflict("the last admin cannot be deleted".into()));
    }
    // The questions they asked go too, not only their name.
    crate::ai_answers::delete_for_user(conn, id)?;
    affected(
        conn.execute("DELETE FROM users WHERE id = ?1", [id])?,
        "user",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_lookup_case_insensitive() {
        let conn = crate::open_in_memory().unwrap();
        assert_eq!(count(&conn).unwrap(), 0);
        let u = create(&conn, " Anna ", Some("Anna B."), "$argon2id$x", Role::Admin).unwrap();
        assert_eq!(u.username, "Anna");
        assert_eq!(u.role, Role::Admin);
        let (found, hash) = get_credentials(&conn, "anna").unwrap().unwrap();
        assert_eq!(found, u);
        assert_eq!(hash.as_deref(), Some("$argon2id$x"));
        assert!(get_credentials(&conn, "bob").unwrap().is_none());
        assert_eq!(found.language_only, None);
        let u = set_language_only(&conn, u.id, Some("de")).unwrap();
        assert_eq!(u.language_only.as_deref(), Some("de"));
        assert_eq!(get_credentials(&conn, "anna").unwrap().unwrap().0, u);
        assert!(set_language_only(&conn, 999, None).is_err());
        assert!(matches!(
            create(&conn, "ANNA", None, "h", Role::Reader),
            Err(DbError::Conflict(_))
        ));
        assert!(matches!(
            create(&conn, "  ", None, "h", Role::Reader),
            Err(DbError::Invalid(_))
        ));
    }

    #[test]
    fn last_admin_is_protected() {
        let conn = crate::open_in_memory().unwrap();
        let a = create(&conn, "admin", None, "h", Role::Admin).unwrap();
        let r = create(&conn, "kid", None, "h", Role::Reader).unwrap();
        let demote = UserUpdate {
            role: Some(Role::Editor),
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, a.id, &demote),
            Err(DbError::Conflict(_))
        ));
        let disable = UserUpdate {
            disabled: Some(true),
            ..Default::default()
        };
        assert!(matches!(
            update(&conn, a.id, &disable),
            Err(DbError::Conflict(_))
        ));
        assert!(matches!(delete(&conn, a.id), Err(DbError::Conflict(_))));

        // With a second admin, the first may step down.
        let promote = UserUpdate {
            role: Some(Role::Admin),
            display_name: Some(Some("Kid")),
            ..Default::default()
        };
        let r = update(&conn, r.id, &promote).unwrap();
        assert_eq!(r.role, Role::Admin);
        assert_eq!(r.display_name.as_deref(), Some("Kid"));
        assert_eq!(update(&conn, a.id, &demote).unwrap().role, Role::Editor);
        delete(&conn, a.id).unwrap();
        assert!(matches!(get(&conn, a.id), Err(DbError::NotFound(_))));
        assert_eq!(list(&conn).unwrap().len(), 1);
    }
}
