//! API (Bearer) tokens. Only a hash of the secret is stored; `prefix` is the
//! visible start of the token so people can tell tokens apart.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::users::{self, User};
use crate::{NOW_MS, Result, found, now_ms, optional, required};

/// What a token may be used for (migration 0031).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The JSON API (`/api`) with the owner's role: every token made
    /// before scopes existed.
    #[default]
    Api,
    /// The MCP endpoint (`/mcp`) only: read-only, capped to the reader
    /// role, refused on `/api`.
    Mcp,
    /// Like [`Scope::Mcp`], plus the MCP tools that add and edit manuals
    /// and devices (nothing that deletes), when the owner is an editor or
    /// admin; refused on `/api`.
    #[serde(rename = "mcp-write")]
    McpWrite,
    /// The folder of manuals over WebDAV (`/dav`) only: read-only, as the
    /// password of an HTTP Basic sign-in; refused everywhere else.
    Webdav,
    /// The Home Assistant integration: `GET /api/ha/summary` and
    /// marking a reminder done (`POST /api/tasks/{id}/done`, only when the
    /// owner may do that in the app), capped to the reader role otherwise;
    /// refused on every other route and on `/mcp`.
    #[serde(rename = "home-assistant")]
    HomeAssistant,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Api => "api",
            Scope::Mcp => "mcp",
            Scope::McpWrite => "mcp-write",
            Scope::Webdav => "webdav",
            Scope::HomeAssistant => "home-assistant",
        }
    }

    /// An unknown stored value (a newer version's scope) is `None`: such a
    /// token is refused everywhere.
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "api" => Some(Scope::Api),
            "mcp" => Some(Scope::Mcp),
            "mcp-write" => Some(Scope::McpWrite),
            "webdav" => Some(Scope::Webdav),
            "home-assistant" => Some(Scope::HomeAssistant),
            _ => None,
        }
    }
}

/// Token metadata (never the secret or its hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiToken {
    pub id: i64,
    pub user_id: i64,
    pub username: String,
    pub name: String,
    /// `api`, `mcp`, `mcp-write`, `webdav` or `home-assistant` (unknown values are shown as
    /// stored).
    pub scope: String,
    pub prefix: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

const SELECT: &str = "SELECT t.id, t.user_id, u.username, t.name, t.prefix, t.created_at, \
                      t.last_used_at, t.expires_at, t.revoked_at, t.scope \
                      FROM api_tokens t JOIN users u ON u.id = t.user_id";

fn from_row(r: &Row<'_>) -> rusqlite::Result<ApiToken> {
    Ok(ApiToken {
        id: r.get(0)?,
        user_id: r.get(1)?,
        username: r.get(2)?,
        name: r.get(3)?,
        prefix: r.get(4)?,
        created_at: r.get(5)?,
        last_used_at: r.get(6)?,
        expires_at: r.get(7)?,
        revoked_at: r.get(8)?,
        scope: r.get(9)?,
    })
}

/// A token of scope [`Scope::Api`].
pub fn create(
    conn: &Connection,
    user_id: i64,
    name: &str,
    token_hash: &str,
    prefix: &str,
    expires_at: Option<i64>,
) -> Result<ApiToken> {
    create_scoped(
        conn,
        user_id,
        name,
        token_hash,
        prefix,
        expires_at,
        Scope::Api,
    )
}

/// A token of `scope`.
pub fn create_scoped(
    conn: &Connection,
    user_id: i64,
    name: &str,
    token_hash: &str,
    prefix: &str,
    expires_at: Option<i64>,
    scope: Scope,
) -> Result<ApiToken> {
    let name = required(name, "token name")?;
    users::get(conn, user_id)?;
    conn.execute(
        "INSERT INTO api_tokens (user_id, name, token_hash, prefix, expires_at, scope)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            user_id,
            name,
            token_hash,
            prefix,
            expires_at,
            scope.as_str()
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<ApiToken> {
    found(
        conn.query_row(&format!("{SELECT} WHERE t.id = ?1"), [id], from_row),
        "API token",
    )
}

pub fn list(conn: &Connection) -> Result<Vec<ApiToken>> {
    let mut stmt = conn.prepare(&format!("{SELECT} ORDER BY t.created_at DESC, t.id DESC"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A token that authenticated: its id, owner and scope (`None`: a scope
/// this version does not know).
#[derive(Debug, Clone)]
pub struct Authenticated {
    pub id: i64,
    pub user: User,
    pub scope: Option<Scope>,
}

/// Resolves a token hash to the token when it is neither revoked nor
/// expired and its user is enabled; records the use.
pub fn authenticate(conn: &Connection, token_hash: &str) -> Result<Option<Authenticated>> {
    let found = find(conn, token_hash)?;
    if let Some(t) = &found {
        record_use(conn, t.id)?;
    }
    Ok(found)
}

/// Records that token `id` was accepted for a request (`last_used_at`).
pub fn record_use(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!("UPDATE api_tokens SET last_used_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    Ok(())
}

/// [`authenticate`] without recording a use: the caller records it with
/// [`record_use`] once a route has accepted the token.
pub fn find(conn: &Connection, token_hash: &str) -> Result<Option<Authenticated>> {
    let found = optional(conn.query_row(
        "SELECT t.id, t.user_id, t.scope FROM api_tokens t JOIN users u ON u.id = t.user_id
         WHERE t.token_hash = ?1 AND t.revoked_at IS NULL
           AND (t.expires_at IS NULL OR t.expires_at > ?2) AND u.disabled = 0",
        params![token_hash, now_ms()],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        },
    ))?;
    let Some((id, user_id, scope)) = found else {
        return Ok(None);
    };
    Ok(Some(Authenticated {
        id,
        user: users::get(conn, user_id)?,
        scope: Scope::parse(&scope),
    }))
}

/// The active token with this hash (not revoked, not expired, its user
/// enabled), without recording a use.
pub fn active_by_hash(conn: &Connection, token_hash: &str) -> Result<Option<ApiToken>> {
    optional(conn.query_row(
        &format!(
            "{SELECT} WHERE t.token_hash = ?1 AND t.revoked_at IS NULL
               AND (t.expires_at IS NULL OR t.expires_at > ?2) AND u.disabled = 0"
        ),
        params![token_hash, now_ms()],
        from_row,
    ))
}

/// Revokes a token (idempotent: an already revoked token keeps its time).
pub fn revoke(conn: &Connection, id: i64) -> Result<ApiToken> {
    get(conn, id)?;
    conn.execute(
        &format!(
            "UPDATE api_tokens SET revoked_at = {NOW_MS} WHERE id = ?1 AND revoked_at IS NULL"
        ),
        [id],
    )?;
    get(conn, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DbError;
    use manualhive_core::domain::Role;

    #[test]
    fn scopes_round_trip() {
        for s in [
            Scope::Api,
            Scope::Mcp,
            Scope::McpWrite,
            Scope::Webdav,
            Scope::HomeAssistant,
        ] {
            assert_eq!(Scope::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
    }

    #[test]
    fn create_authenticate_revoke() {
        let conn = crate::open_in_memory().unwrap();
        let u = users::create(&conn, "a", None, "h", Role::Admin).unwrap();
        let t = create(&conn, u.id, "HA", "th", "mht_ab", None).unwrap();
        assert_eq!((t.username.as_str(), t.revoked_at), ("a", None));
        let a = authenticate(&conn, "th").unwrap().unwrap();
        assert_eq!((a.id, a.user.id, a.scope), (t.id, u.id, Some(Scope::Api)));
        assert_eq!(t.scope, "api");
        assert!(get(&conn, t.id).unwrap().last_used_at.is_some());
        assert!(authenticate(&conn, "nope").unwrap().is_none());

        let expired = create(&conn, u.id, "old", "eh", "mht_cd", Some(now_ms() - 1)).unwrap();
        assert!(authenticate(&conn, "eh").unwrap().is_none());
        assert_eq!(list(&conn).unwrap().len(), 2);

        let r = revoke(&conn, t.id).unwrap();
        assert!(r.revoked_at.is_some());
        assert_eq!(revoke(&conn, t.id).unwrap().revoked_at, r.revoked_at);
        assert!(authenticate(&conn, "th").unwrap().is_none());
        assert!(matches!(revoke(&conn, 999), Err(DbError::NotFound(_))));
        assert!(matches!(
            create(&conn, 999, "x", "zz", "p", None),
            Err(DbError::NotFound(_))
        ));
        assert!(get(&conn, expired.id).is_ok());

        let m = create_scoped(&conn, u.id, "mcp", "mh", "mht_ef", None, Scope::Mcp).unwrap();
        assert_eq!(m.scope, "mcp");
        assert_eq!(
            authenticate(&conn, "mh").unwrap().unwrap().scope,
            Some(Scope::Mcp)
        );
        let h = create_scoped(
            &conn,
            u.id,
            "ha",
            "hh",
            "mht_gh",
            None,
            Scope::HomeAssistant,
        )
        .unwrap();
        assert_eq!(h.scope, "home-assistant");
        assert_eq!(
            authenticate(&conn, "hh").unwrap().unwrap().scope,
            Some(Scope::HomeAssistant)
        );
        assert_eq!(
            serde_json::to_value(Scope::HomeAssistant).unwrap(),
            serde_json::json!("home-assistant")
        );
        conn.execute(
            "UPDATE api_tokens SET scope = 'future' WHERE id = ?1",
            [m.id],
        )
        .unwrap();
        assert_eq!(authenticate(&conn, "mh").unwrap().unwrap().scope, None);
    }
}
