//! Share links: per-recipient links for people outside the
//! household, for a device, a location (with its sub-locations) or a whole
//! space. Only the SHA-256 of the secret is stored; the server shows the
//! secret once. See `migrations/0035_share_links.sql`.
//!
//! A technician pass (`migrations/0036_technician_pass.sql`) is a
//! share link of the kind [`Kind::Technician`]: one device, at most
//! [`TECHNICIAN_MAX_DAYS`] days, with an optional note from its creator.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, Result, affected, found};

/// Longest recipient name (characters).
pub const MAX_RECIPIENT_CHARS: usize = 100;
/// Longest note on a technician pass (characters).
pub const MAX_NOTE_CHARS: usize = 1000;
/// Longest expiry of a technician pass, in days (the database refuses
/// more).
pub const TECHNICIAN_MAX_DAYS: i64 = 14;
/// Views kept per link (older ones are deleted as new ones come in; the
/// count keeps counting).
pub const MAX_VIEWS_KEPT: i64 = 200;

/// What a link shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Device(i64),
    Location(i64),
    Space(i64),
}

impl Target {
    fn scope(self) -> &'static str {
        match self {
            Target::Device(_) => "device",
            Target::Location(_) => "location",
            Target::Space(_) => "space",
        }
    }
}

/// The kind of a link.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A share link: notes, house essentials, official links.
    #[default]
    Share,
    /// A technician pass: one device's nameplate, serial number and
    /// fault history for one repair visit.
    Technician,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::Share => "share",
            Kind::Technician => "technician",
        }
    }

    fn parse(s: &str) -> Kind {
        if s == "technician" {
            Kind::Technician
        } else {
            Kind::Share
        }
    }
}

/// One share link, as its creators see it (never the secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShareLink {
    pub id: i64,
    pub space_id: i64,
    /// `device`, `location` or `space`.
    pub scope: String,
    /// `share` or `technician`.
    pub kind: Kind,
    /// The creator's note (technician passes only).
    pub note: Option<String>,
    pub device_id: Option<i64>,
    pub location_id: Option<i64>,
    pub recipient: String,
    pub include_files: bool,
    pub allow_download: bool,
    pub created_by: Option<i64>,
    /// Display name (or username) of the creator, if the user still exists.
    pub creator: Option<String>,
    /// ms since epoch
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    pub view_count: i64,
    pub last_view_at: Option<i64>,
}

impl ShareLink {
    /// What the link shares.
    pub fn target(&self) -> Target {
        match (self.device_id, self.location_id) {
            (Some(d), _) => Target::Device(d),
            (None, Some(l)) => Target::Location(l),
            (None, None) => Target::Space(self.space_id),
        }
    }

    pub fn is_technician(&self) -> bool {
        self.kind == Kind::Technician
    }

    /// Neither revoked nor expired at `now` (ms).
    pub fn is_active(&self, now: i64) -> bool {
        self.revoked_at.is_none() && now < self.expires_at
    }
}

/// A new link.
#[derive(Debug, Clone)]
pub struct NewShareLink<'a> {
    pub space_id: i64,
    pub target: Target,
    pub kind: Kind,
    /// Technician passes only (see [`note`]).
    pub note: Option<&'a str>,
    /// SHA-256 of the secret, lowercase hex.
    pub token_hash: &'a str,
    pub recipient: &'a str,
    pub include_files: bool,
    pub allow_download: bool,
    pub created_by: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
}

/// One logged view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    /// ms since epoch
    pub at: i64,
    /// `overview`, `manual` or `download`.
    pub what: String,
    pub browser: String,
    pub os: String,
}

const SELECT: &str = "SELECT l.id, l.space_id, l.scope, l.device_id, l.location_id, l.recipient,
        l.include_files, l.allow_download, l.created_by, coalesce(u.display_name, u.username),
        l.created_at, l.expires_at, l.revoked_at, l.view_count, l.last_view_at, l.kind, l.note
     FROM share_links l LEFT JOIN users u ON u.id = l.created_by";

fn from_row(r: &Row<'_>) -> rusqlite::Result<ShareLink> {
    Ok(ShareLink {
        id: r.get(0)?,
        space_id: r.get(1)?,
        scope: r.get(2)?,
        device_id: r.get(3)?,
        location_id: r.get(4)?,
        recipient: r.get(5)?,
        include_files: r.get(6)?,
        allow_download: r.get(7)?,
        created_by: r.get(8)?,
        creator: r.get(9)?,
        created_at: r.get(10)?,
        expires_at: r.get(11)?,
        revoked_at: r.get(12)?,
        view_count: r.get(13)?,
        last_view_at: r.get(14)?,
        kind: Kind::parse(&r.get::<_, String>(15)?),
        note: r.get(16)?,
    })
}

/// The trimmed recipient name, or why it is refused.
pub fn recipient(value: &str) -> Result<String> {
    let v = value.trim();
    if v.is_empty() {
        return Err(DbError::Invalid("name the recipient".into()));
    }
    if v.chars().count() > MAX_RECIPIENT_CHARS {
        return Err(DbError::Invalid(format!(
            "the recipient's name is too long (at most {MAX_RECIPIENT_CHARS} characters)"
        )));
    }
    if v.chars().any(char::is_control) || manualhive_core::text::has_format_control(v) {
        return Err(DbError::Invalid(
            "the recipient's name must not contain control or text-direction characters".into(),
        ));
    }
    Ok(v.to_owned())
}

/// The trimmed note of a technician pass (`None` when empty), or why it
/// is refused. Line breaks and tabs are kept; other control characters
/// are refused.
pub fn note(value: Option<&str>) -> Result<Option<String>> {
    let Some(v) = value.map(|v| v.replace("\r\n", "\n")) else {
        return Ok(None);
    };
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    if v.chars().count() > MAX_NOTE_CHARS {
        return Err(DbError::Invalid(format!(
            "the note is too long (at most {MAX_NOTE_CHARS} characters)"
        )));
    }
    if v.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(DbError::Invalid(
            "the note must not contain control characters".into(),
        ));
    }
    // Bidi overrides and other invisible format characters could make the
    // note read differently from what was typed.
    if manualhive_core::text::has_format_control(v) {
        return Err(DbError::Invalid(
            "the note must not contain invisible text-direction or format characters".into(),
        ));
    }
    Ok(Some(v.to_owned()))
}

/// Stores a new link.
pub fn create(conn: &Connection, l: &NewShareLink<'_>) -> Result<ShareLink> {
    let name = recipient(l.recipient)?;
    if l.allow_download && !l.include_files {
        return Err(DbError::Invalid(
            "the PDF download needs the manual files to be included".into(),
        ));
    }
    let note = note(l.note)?;
    if l.kind == Kind::Technician {
        if !matches!(l.target, Target::Device(_)) {
            return Err(DbError::Invalid(
                "a technician pass is made for one device".into(),
            ));
        }
        if l.expires_at - l.created_at > TECHNICIAN_MAX_DAYS * 86_400_000 {
            return Err(DbError::Invalid(format!(
                "a technician pass works for at most {TECHNICIAN_MAX_DAYS} days"
            )));
        }
    } else if note.is_some() {
        return Err(DbError::Invalid(
            "only a technician pass carries a note".into(),
        ));
    }
    let (device, location) = match l.target {
        Target::Device(d) => (Some(d), None),
        Target::Location(x) => (None, Some(x)),
        Target::Space(s) => {
            if s != l.space_id {
                return Err(DbError::Invalid("the space does not match".into()));
            }
            (None, None)
        }
    };
    conn.execute(
        "INSERT INTO share_links (space_id, scope, device_id, location_id, token_hash, recipient,
             include_files, allow_download, created_by, created_at, expires_at, kind, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            l.space_id,
            l.target.scope(),
            device,
            location,
            l.token_hash,
            name,
            l.include_files,
            l.allow_download,
            l.created_by,
            l.created_at,
            l.expires_at,
            l.kind.as_str(),
            note
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<ShareLink> {
    found(
        conn.query_row(&format!("{SELECT} WHERE l.id = ?1"), [id], from_row),
        "share link",
    )
}

/// The link whose secret hashes to `token_hash` (an equality lookup on
/// the stored hash: the time it takes does not depend on how much of a
/// guessed secret is right).
pub fn by_hash(conn: &Connection, token_hash: &str) -> Result<Option<ShareLink>> {
    Ok(conn
        .query_row(
            &format!("{SELECT} WHERE l.token_hash = ?1"),
            [token_hash],
            from_row,
        )
        .optional()?)
}

/// The links made for `target`, newest first.
pub fn list_for(conn: &Connection, target: Target) -> Result<Vec<ShareLink>> {
    let (cond, id) = match target {
        Target::Device(d) => ("l.device_id = ?1", d),
        Target::Location(x) => ("l.location_id = ?1", x),
        Target::Space(s) => ("l.scope = 'space' AND l.space_id = ?1", s),
    };
    let mut stmt = conn.prepare(&format!("{SELECT} WHERE {cond} ORDER BY l.id DESC"))?;
    let rows = stmt.query_map([id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Revokes a link at `now` (ms); revoking again keeps the first time.
pub fn revoke(conn: &Connection, id: i64, now: i64) -> Result<ShareLink> {
    affected(
        conn.execute(
            "UPDATE share_links SET revoked_at = coalesce(revoked_at, ?2) WHERE id = ?1",
            (id, now),
        )?,
        "share link",
    )?;
    get(conn, id)
}

/// What [`revoke_all`] revoked: the links that were still active, by kind,
/// and the expired ones that were not revoked yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedAll {
    pub share_links: usize,
    pub technician_passes: usize,
    pub expired: usize,
}

impl RevokedAll {
    /// Links a guest could still open before the revocation.
    pub fn active(&self) -> usize {
        self.share_links + self.technician_passes
    }
}

/// Revokes every link not revoked yet at `now` (ms), expired ones
/// included (a restore: whatever the clock says, no secret from the
/// backup keeps working). The rows stay, with their view logs.
pub fn revoke_all(conn: &Connection, now: i64) -> Result<RevokedAll> {
    let tx = conn.unchecked_transaction()?;
    let mut out = RevokedAll::default();
    {
        let mut stmt = tx.prepare(
            "SELECT kind, expires_at > ?1, count(*) FROM share_links
             WHERE revoked_at IS NULL GROUP BY 1, 2",
        )?;
        let rows = stmt.query_map([now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (kind, active, n) = row?;
            let n = usize::try_from(n).unwrap_or(0);
            match (active, kind.as_str()) {
                (false, _) => out.expired += n,
                (true, "technician") => out.technician_passes += n,
                (true, _) => out.share_links += n,
            }
        }
    }
    tx.execute(
        "UPDATE share_links SET revoked_at = ?1 WHERE revoked_at IS NULL",
        [now],
    )?;
    tx.commit()?;
    Ok(out)
}

/// Logs a view and counts it; keeps the newest [`MAX_VIEWS_KEPT`] views.
pub fn record_view(
    conn: &Connection,
    id: i64,
    now: i64,
    what: &str,
    browser: &str,
    os: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO share_link_views (link_id, at, what, browser, os)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, now, what, browser, os],
    )?;
    conn.execute(
        "UPDATE share_links SET view_count = view_count + 1, last_view_at = ?2 WHERE id = ?1",
        (id, now),
    )?;
    conn.execute(
        "DELETE FROM share_link_views WHERE link_id = ?1 AND id <=
             (SELECT id FROM share_link_views WHERE link_id = ?1
               ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        (id, MAX_VIEWS_KEPT),
    )?;
    Ok(())
}

/// The logged views of a link, newest first.
pub fn views(conn: &Connection, id: i64) -> Result<Vec<View>> {
    let mut stmt = conn.prepare(
        "SELECT at, what, browser, os FROM share_link_views
         WHERE link_id = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([id], |r| {
        Ok(View {
            at: r.get(0)?,
            what: r.get(1)?,
            browser: r.get(2)?,
            os: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn hash(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    #[test]
    fn create_find_revoke_and_log() {
        let conn = crate::open_in_memory().unwrap();
        let dev = crate::devices::create(
            &conn,
            HOME,
            &crate::devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let h = hash('a');
        let new = NewShareLink {
            space_id: HOME,
            target: Target::Device(dev.id),
            kind: Kind::Share,
            note: None,
            token_hash: &h,
            recipient: "  Anna (house sitter) ",
            include_files: true,
            allow_download: false,
            created_by: None,
            created_at: 1000,
            expires_at: 5000,
        };
        let l = create(&conn, &new).unwrap();
        assert_eq!(l.recipient, "Anna (house sitter)");
        assert_eq!(l.target(), Target::Device(dev.id));
        assert!(l.is_active(4999) && !l.is_active(5000));
        assert_eq!(by_hash(&conn, &h).unwrap().unwrap().id, l.id);
        assert!(by_hash(&conn, &hash('b')).unwrap().is_none());
        // The same secret twice is refused by the database.
        assert!(create(&conn, &new).is_err());
        // No download without the files; no empty recipient.
        let h2 = hash('c');
        let mut bad = NewShareLink {
            token_hash: &h2,
            allow_download: true,
            include_files: false,
            ..new.clone()
        };
        assert!(matches!(create(&conn, &bad), Err(DbError::Invalid(_))));
        bad.allow_download = false;
        bad.recipient = " ";
        assert!(matches!(create(&conn, &bad), Err(DbError::Invalid(_))));
        // Not a hex hash: refused by the schema.
        bad.recipient = "Bo";
        bad.token_hash = "secret";
        assert!(create(&conn, &bad).is_err());

        assert_eq!(list_for(&conn, Target::Device(dev.id)).unwrap().len(), 1);
        assert!(list_for(&conn, Target::Space(HOME)).unwrap().is_empty());

        for i in 0..(MAX_VIEWS_KEPT + 5) {
            record_view(&conn, l.id, 2000 + i, "overview", "Firefox", "Linux").unwrap();
        }
        let l2 = get(&conn, l.id).unwrap();
        assert_eq!(l2.view_count, MAX_VIEWS_KEPT + 5);
        assert_eq!(l2.last_view_at, Some(2000 + MAX_VIEWS_KEPT + 4));
        let v = views(&conn, l.id).unwrap();
        assert_eq!(v.len() as i64, MAX_VIEWS_KEPT);
        assert_eq!(v[0].at, 2000 + MAX_VIEWS_KEPT + 4);

        let r = revoke(&conn, l.id, 3000).unwrap();
        assert_eq!(r.revoked_at, Some(3000));
        assert_eq!(revoke(&conn, l.id, 4000).unwrap().revoked_at, Some(3000));
        assert!(!r.is_active(3001));

        // Technician passes: one device, at most 14 days; only they
        // carry a note.
        let h4 = hash('e');
        let tech = NewShareLink {
            token_hash: &h4,
            kind: Kind::Technician,
            note: Some("  The fault started\r\nafter the power cut. "),
            expires_at: 1000 + TECHNICIAN_MAX_DAYS * 86_400_000,
            ..new.clone()
        };
        let t = create(&conn, &tech).unwrap();
        assert!(t.is_technician());
        assert_eq!(
            t.note.as_deref(),
            Some("The fault started\nafter the power cut.")
        );
        let h5 = hash('f');
        for bad in [
            NewShareLink {
                token_hash: &h5,
                expires_at: tech.expires_at + 1,
                ..tech.clone()
            },
            NewShareLink {
                token_hash: &h5,
                target: Target::Space(HOME),
                ..tech.clone()
            },
            NewShareLink {
                token_hash: &h5,
                kind: Kind::Share,
                ..tech.clone()
            },
            NewShareLink {
                token_hash: &h5,
                note: Some("bell\u{7}"),
                ..tech.clone()
            },
        ] {
            assert!(matches!(create(&conn, &bad), Err(DbError::Invalid(_))));
        }
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        assert!(note(Some(&long)).is_err());
        assert_eq!(note(Some("  ")).unwrap(), None);
        // Bidi overrides and other format characters are refused.
        for bad in [
            "call \u{202E}0800",
            "\u{2066}x\u{2069}",
            "zero\u{200B}width",
        ] {
            assert!(note(Some(bad)).is_err(), "{bad:?}");
            assert!(recipient(bad).is_err(), "{bad:?}");
        }
        assert!(note(Some("Grüße 👨\u{200D}🔧")).is_ok());
        // The database refuses them too, however they are written.
        for sql in [
            "UPDATE share_links SET expires_at = created_at + 15 * 86400000 WHERE kind = 'technician'",
            "UPDATE share_links SET note = 'x' WHERE kind = 'share'",
        ] {
            assert!(conn.execute(sql, []).is_err(), "{sql}");
        }

        // A device moving to another space drops its links.
        let flat = crate::spaces::create(&conn, "Flat").unwrap();
        conn.execute(
            "UPDATE devices SET space_id = ?1 WHERE id = ?2",
            (flat.id, dev.id),
        )
        .unwrap();
        assert!(list_for(&conn, Target::Device(dev.id)).unwrap().is_empty());
        // A link for a device of another space is refused.
        let h3 = hash('d');
        let other = NewShareLink {
            token_hash: &h3,
            ..new.clone()
        };
        assert!(create(&conn, &other).is_err());
    }
}
