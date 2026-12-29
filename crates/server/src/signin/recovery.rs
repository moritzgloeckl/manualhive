//! Local recovery for an operator who can no longer sign in (run on the
//! server against the data directory: `manualhive admin …`). Nothing here
//! is reachable over HTTP.

use manualhive_core::domain::Role;
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::users::{self, UserUpdate};
use manualhive_db::{Database, sessions, settings};
use serde::{Deserialize, Serialize};

use super::{load, save};
use crate::auth;

/// What [`reset_password`] did.
#[derive(Debug)]
pub struct Reset {
    pub username: String,
    pub role: Role,
    /// The new password (shown once to the operator).
    pub password: String,
    /// The account is not an admin and password sign-in is admin-only, so
    /// the new password does not let it in until
    /// [`enable_password_login`] runs (or an admin allows it).
    pub password_login_blocked: bool,
}

/// Settings key of the recovery actions: an audit record of the last
/// [`MAX_NOTICES`], each reported once in the server log.
pub const NOTICES_KEY: &str = "sign_in_recovery_notices";
/// Most notices kept (the oldest go first).
const MAX_NOTICES: usize = 50;

/// One recovery action. It is reported as a warning in the server log the
/// next time the server starts (the CLI runs in its own process, so it
/// cannot write to a running server's log) and then kept, marked
/// `reported`, as an audit record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Notice {
    pub action: String,
    pub username: Option<String>,
    pub at: String,
    /// Already written to the server log.
    #[serde(default)]
    pub reported: bool,
}

fn note(conn: &Connection, action: &str, username: Option<&str>) -> Result<(), String> {
    let mut notices: Vec<Notice> = settings::get(conn, NOTICES_KEY)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let at: String = conn
        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    notices.push(Notice {
        action: action.to_owned(),
        username: username.map(str::to_owned),
        at,
        reported: false,
    });
    let excess = notices.len().saturating_sub(MAX_NOTICES);
    notices.drain(..excess);
    settings::set(conn, NOTICES_KEY, &notices).map_err(|e| e.to_string())
}

/// Returns the recovery actions not reported yet and marks them reported
/// (the server logs each as a warning at startup); the records stay.
pub fn take_notices(conn: &mut Connection) -> Result<Vec<Notice>, String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut notices: Vec<Notice> = settings::get(&tx, NOTICES_KEY)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let fresh: Vec<Notice> = notices.iter().filter(|n| !n.reported).cloned().collect();
    if !fresh.is_empty() {
        for n in &mut notices {
            n.reported = true;
        }
        settings::set(&tx, NOTICES_KEY, &notices).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(fresh)
}

/// Every recovery action kept (newest last), reported or not.
pub fn notices(conn: &Connection) -> Result<Vec<Notice>, String> {
    Ok(settings::get(conn, NOTICES_KEY)
        .map_err(|e| e.to_string())?
        .unwrap_or_default())
}

/// Gives `username` a new random password, enables the account and signs
/// it out everywhere. Admins can always sign in with a password, so this
/// restores access to an admin account whatever the sign-in settings say.
pub fn reset_password(db: &Database, username: &str) -> Result<Reset, String> {
    let password = auth::random_hex(12);
    let hash = auth::hash_password(&password).map_err(|e| e.message)?;
    let mut conn = db.connect().map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let user = users::by_username(&tx, username)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("there is no user {username:?}"))?;
    let user = users::update(
        &tx,
        user.id,
        &UserUpdate {
            display_name: None,
            role: None,
            disabled: Some(false),
            password_hash: Some(&hash),
        },
    )
    .map_err(|e| e.to_string())?;
    sessions::delete_for_user(&tx, user.id).map_err(|e| e.to_string())?;
    let settings = load(&tx).map_err(|e| e.message)?;
    note(&tx, "reset-password", Some(&user.username))?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Reset {
        password_login_blocked: !super::password_allowed(&settings, user.role),
        username: user.username,
        role: user.role,
        password,
    })
}

/// Lets readers and editors sign in with their passwords again.
pub fn enable_password_login(db: &Database) -> Result<(), String> {
    let mut conn = db.connect().map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut s = load(&tx).map_err(|e| e.message)?;
    s.password.non_admins = true;
    save(&tx, &s).map_err(|e| e.message)?;
    note(&tx, "enable-password-login", None)?;
    tx.commit().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resets_and_reenables() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let conn = db.connect().unwrap();
        let a = users::create(&conn, "root", None, "x", Role::Admin).unwrap();
        users::create(&conn, "spare", None, "x", Role::Admin).unwrap();
        users::update(
            &conn,
            a.id,
            &UserUpdate {
                display_name: None,
                role: None,
                disabled: Some(true),
                password_hash: None,
            },
        )
        .unwrap();
        let r = reset_password(&db, "root").unwrap();
        assert_eq!(r.role, Role::Admin);
        assert!(!r.password_login_blocked);
        let u = users::get(&conn, a.id).unwrap();
        assert!(!u.disabled);
        let (_, hash) = users::get_credentials(&conn, "root").unwrap().unwrap();
        assert!(auth::verify_password(&r.password, &hash.unwrap()));
        assert!(reset_password(&db, "nobody").is_err());

        let mut s = load(&conn).unwrap();
        s.password.non_admins = false;
        save(&conn, &s).unwrap();
        users::create(&conn, "kid", None, "x", Role::Reader).unwrap();
        assert!(reset_password(&db, "kid").unwrap().password_login_blocked);
        enable_password_login(&db).unwrap();
        assert!(load(&conn).unwrap().password.non_admins);
        assert!(!reset_password(&db, "kid").unwrap().password_login_blocked);

        // Every action is waiting for the server log, once.
        let mut conn = db.connect().unwrap();
        let notices = take_notices(&mut conn).unwrap();
        let actions: Vec<_> = notices
            .iter()
            .map(|n| (n.action.as_str(), n.username.as_deref()))
            .collect();
        assert_eq!(
            actions,
            [
                ("reset-password", Some("root")),
                ("reset-password", Some("kid")),
                ("enable-password-login", None),
                ("reset-password", Some("kid")),
            ]
        );
        assert!(take_notices(&mut conn).unwrap().is_empty());
        // ... and stays on record.
        let kept = super::notices(&conn).unwrap();
        assert_eq!(kept.len(), 4);
        assert!(kept.iter().all(|n| n.reported));
        reset_password(&db, "root").unwrap();
        let fresh = take_notices(&mut conn).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(super::notices(&conn).unwrap().len(), 5);
    }
}
