//! Share links: per-recipient links for people outside
//! the household, for a device, a location (with its sub-locations) or a
//! whole space ("house manual").
//!
//! The model:
//! - **Off by default.** An admin turns them on ([`Settings`], `PUT
//!   /api/settings/share-links`). While off, every `/s/…` address answers
//!   the same 404 as an unknown link and the app hides the create form.
//! - **Unguessable.** A link's secret is 32 random bytes (256 bits) in
//!   URL-safe base64 ([`new_secret`]). Only its SHA-256 is stored; the
//!   secret is shown once. A presented secret is hashed and looked up by
//!   equality on the hash, so the lookup time does not depend on how close
//!   a guess is.
//! - **Expiring, revocable, listed.** Every link has an expiry of at most
//!   [`MAX_DAYS`] days, is listed where it was made (the device, location
//!   or space) and can be revoked at once. Unknown, expired, revoked and
//!   switched-off links get byte-identical 404s ([`guest`]).
//! - **Views are logged** for the creators: time, what was opened and a
//!   coarse client (browser family and operating system, [`coarse_client`]);
//!   never the address or the full user agent.
//! - **Guessing is limited** per client address ([`Guard`]): after
//!   [`MISSES_PER_WINDOW`] failed lookups in [`MISS_WINDOW`] the address
//!   gets 429 for every `/s/…` request until the window ends.
//! - **Read-only, redacted.** Guest pages are built from
//!   [`crate::handover::redact::for_guests`], the redaction choke point:
//!   notes, house essentials, official links and, only when the creator
//!   included them, the manuals as rendered page images (the raw PDF only
//!   when the creator allowed the download). No search, AI, editor data,
//!   receipts, warranty papers, prices, sellers or assignees; nothing of
//!   another space. A device link shows the house essentials that point to
//!   the device's documents only; location and space links show their
//!   location's essentials.
//! - **Technician passes** are links of the kind `technician` for
//!   one device and at most 14 days. Only they show the device's serial
//!   number, nameplate photo ([`nameplate_photo`], re-encoded per request)
//!   and fault history ([`crate::handover::redact::for_technician`]), and
//!   the creator's note; no house essentials and no household notes.

pub mod guest;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use manualhive_db::share_links::{self, ShareLink, Target};
use manualhive_db::spaces::in_list;
use serde::{Deserialize, Serialize};

use crate::api::ApiError;

/// Settings key of [`Settings`].
pub const SETTINGS_KEY: &str = "share_links";
/// Longest expiry of a link, in days.
pub const MAX_DAYS: i64 = 90;
/// Random bytes in a link's secret (256 bits).
pub const SECRET_BYTES: usize = 32;
/// Length of a secret in URL-safe base64 without padding.
pub const SECRET_CHARS: usize = 43;
/// Failed lookups one client address may make per [`MISS_WINDOW`].
pub const MISSES_PER_WINDOW: u32 = 30;
/// The window of [`MISSES_PER_WINDOW`].
pub const MISS_WINDOW: Duration = Duration::from_secs(600);
/// Client addresses tracked at most (the oldest windows go first).
const MAX_TRACKED: usize = 10_000;

/// The admin switch (off by default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
}

pub fn load(conn: &Connection) -> Result<Settings, ApiError> {
    Ok(settings::get::<Settings>(conn, SETTINGS_KEY)?.unwrap_or_default())
}

/// Settings key of the restore revocations ([`RestoreRevocation`]), an
/// audit record of the newest [`MAX_RESTORE_RECORDS`].
pub const RESTORE_KEY: &str = "share_links_restore_revocations";
/// Restore revocations kept (the oldest go first).
const MAX_RESTORE_RECORDS: usize = 20;

/// A restore revoked every link of the backup: a backup may be older
/// than a revocation, and a restored copy may run next to the original, so
/// no secret from a backup keeps working. Kept as an audit record, logged
/// as a warning at the next server start and shown to admins next to the
/// share-link switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreRevocation {
    /// When the restore ran (UTC, ISO 8601).
    pub at: String,
    /// Share links and technician passes that were still active.
    pub share_links: usize,
    pub technician_passes: usize,
    /// Expired links that had not been revoked (marked revoked too).
    #[serde(default)]
    pub expired: usize,
    /// Already written to the server log (internal: never sent to clients).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reported: bool,
    /// An admin dismissed the notice next to the share-link switch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
}

impl RestoreRevocation {
    /// Whether the restore revoked anything at all.
    pub fn revoked_any(&self) -> bool {
        self.share_links + self.technician_passes + self.expired > 0
    }
}

/// Revokes every link not revoked yet (rows and view logs stay) and keeps
/// a [`RestoreRevocation`] record when it revoked any (r2 finding 3:
/// a restore of a backup without links, like the demo's at every boot,
/// leaves no record, no startup warning and no notice). Called by every
/// restore path; returns the counts either way.
pub fn revoke_after_restore(conn: &Connection) -> manualhive_db::Result<RestoreRevocation> {
    let revoked = share_links::revoke_all(conn, manualhive_db::now_ms())?;
    let at: String = conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| {
        r.get(0)
    })?;
    let record = RestoreRevocation {
        at,
        share_links: revoked.share_links,
        technician_passes: revoked.technician_passes,
        expired: revoked.expired,
        reported: false,
        dismissed: false,
    };
    if !record.revoked_any() {
        return Ok(record);
    }
    let mut records = restore_revocations(conn)?;
    records.push(record.clone());
    let excess = records.len().saturating_sub(MAX_RESTORE_RECORDS);
    records.drain(..excess);
    settings::set(conn, RESTORE_KEY, &records)?;
    Ok(record)
}

/// The newest restore revocation, unless an admin dismissed its notice.
pub fn last_restore_notice(conn: &Connection) -> manualhive_db::Result<Option<RestoreRevocation>> {
    Ok(restore_revocations(conn)?.pop().filter(|r| !r.dismissed))
}

/// Dismisses the notice of the newest restore revocation (the record stays
/// for the audit). Returns whether there was one to dismiss.
pub fn dismiss_restore_notice(conn: &Connection) -> manualhive_db::Result<bool> {
    let mut records = restore_revocations(conn)?;
    match records.last_mut() {
        Some(r) if !r.dismissed => {
            r.dismissed = true;
            settings::set(conn, RESTORE_KEY, &records)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Every restore revocation kept (newest last).
pub fn restore_revocations(conn: &Connection) -> manualhive_db::Result<Vec<RestoreRevocation>> {
    Ok(settings::get(conn, RESTORE_KEY)?.unwrap_or_default())
}

/// Returns the restore revocations not logged yet and marks them reported
/// (the server logs each as a warning at startup); the records stay.
pub fn take_restore_revocations(
    conn: &Connection,
) -> manualhive_db::Result<Vec<RestoreRevocation>> {
    let mut records = restore_revocations(conn)?;
    let fresh: Vec<RestoreRevocation> = records.iter().filter(|r| !r.reported).cloned().collect();
    if !fresh.is_empty() {
        for r in &mut records {
            r.reported = true;
        }
        settings::set(conn, RESTORE_KEY, &records)?;
    }
    Ok(fresh)
}

/// A new secret (shown once) and the hash the database stores.
pub fn new_secret() -> (String, String) {
    let mut bytes = [0u8; SECRET_BYTES];
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let hash = crate::auth::hash_token(&secret);
    (secret, hash)
}

/// The hash of a presented secret, or `None` when it cannot be one (wrong
/// length or characters: no lookup is made).
pub fn secret_hash(secret: &str) -> Option<String> {
    let well_formed = secret.len() == SECRET_CHARS
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    well_formed.then(|| crate::auth::hash_token(secret))
}

/// A coarse description of the client for the view log: browser family
/// and operating system, from the `User-Agent`. Nothing else of it
/// is kept.
pub fn coarse_client(user_agent: Option<&str>) -> (&'static str, &'static str) {
    let ua = user_agent.unwrap_or("");
    let lower = ua.to_ascii_lowercase();
    let has = |s: &str| ua.contains(s);
    let browser = if ua.is_empty() {
        "Unknown"
    } else if [
        "bot",
        "crawler",
        "spider",
        "curl/",
        "wget/",
        "python",
        "httpclient",
    ]
    .iter()
    .any(|w| lower.contains(w))
    {
        "Bot or script"
    } else if has("Edg/") || has("EdgA/") || has("EdgiOS/") {
        "Edge"
    } else if has("OPR/") || has("Opera") {
        "Opera"
    } else if has("SamsungBrowser/") {
        "Samsung Internet"
    } else if has("Firefox/") || has("FxiOS/") {
        "Firefox"
    } else if has("CriOS/") || has("Chrome/") || has("Chromium/") {
        "Chrome"
    } else if has("Safari/") {
        "Safari"
    } else {
        "Other"
    };
    let os = if ua.is_empty() {
        "Unknown"
    } else if has("Android") {
        "Android"
    } else if has("iPhone") || has("iPad") || has("iPod") {
        "iOS"
    } else if has("Windows") {
        "Windows"
    } else if has("CrOS") {
        "ChromeOS"
    } else if has("Mac OS X") || has("Macintosh") {
        "macOS"
    } else if has("Linux") {
        "Linux"
    } else {
        "Other"
    };
    (browser, os)
}

/// Failed-lookup limit per client address (in memory; resets on restart).
#[derive(Debug, Clone, Default)]
pub struct Guard {
    misses: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

impl Guard {
    /// `Some(retry_after)` while `client` has used up its misses.
    pub fn limited(&self, client: &str) -> Option<Duration> {
        let key = crate::signin::limiter_key(client);
        let now = Instant::now();
        let map = self.misses.lock().unwrap_or_else(|e| e.into_inner());
        let (start, n) = map.get(&key)?;
        let elapsed = now.duration_since(*start);
        (elapsed < MISS_WINDOW && *n >= MISSES_PER_WINDOW).then(|| {
            MISS_WINDOW
                .saturating_sub(elapsed)
                .max(Duration::from_secs(1))
        })
    }

    /// Counts a failed lookup from `client`.
    pub fn miss(&self, client: &str) {
        let key = crate::signin::limiter_key(client);
        let now = Instant::now();
        let mut map = self.misses.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_TRACKED && !map.contains_key(&key) {
            map.retain(|_, (start, _)| now.duration_since(*start) < MISS_WINDOW);
            if map.len() >= MAX_TRACKED {
                // Still full of live windows: drop the oldest.
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (start, _))| *start)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
        }
        let entry = map.entry(key).or_insert((now, 0));
        if now.duration_since(entry.0) >= MISS_WINDOW {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }
}

/// What a link shares right now.
#[derive(Debug, Clone)]
pub struct Shared {
    pub link: ShareLink,
    /// Devices in scope (all in the link's space).
    pub devices: Vec<i64>,
    /// House essentials in scope.
    pub essentials: Vec<i64>,
    /// Stored manuals the guest may view page by page: empty unless the
    /// creator included the files. Files of the shared devices and of the
    /// shared essentials, never receipts or warranty papers.
    pub documents: HashSet<i64>,
}

fn ids(
    conn: &Connection,
    sql: &str,
    params: impl manualhive_db::rusqlite::Params,
) -> Result<Vec<i64>, ApiError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The location `root` (in `space`) and everything below it; empty when
/// there is no such location there.
fn subtree(conn: &Connection, root: i64, space: i64) -> Result<Vec<i64>, ApiError> {
    ids(
        conn,
        "WITH RECURSIVE t(id) AS (
             SELECT id FROM locations WHERE id = ?1 AND space_id = ?2
             UNION
             SELECT l.id FROM locations l JOIN t ON l.parent_id = t.id WHERE l.space_id = ?2
         )
         SELECT id FROM t",
        (root, space),
    )
}

/// The link the secret `hash` names when guests may use it at `now`:
/// share links are on, the link is neither revoked nor expired and what it
/// shares still exists in its space. `None` otherwise (every case alike).
pub fn resolve(conn: &Connection, hash: &str, now: i64) -> Result<Option<Shared>, ApiError> {
    // The link is looked up whether or not sharing is on, so the answer
    // takes the same time either way.
    let found = share_links::by_hash(conn, hash)?;
    let enabled = load(conn)?.enabled;
    let Some(link) = found.filter(|l| enabled && l.is_active(now)) else {
        return Ok(None);
    };
    let space = link.space_id;
    let (devices, essentials) = match link.target() {
        Target::Device(d) => {
            let devices = ids(
                conn,
                "SELECT id FROM devices WHERE id = ?1 AND space_id = ?2",
                (d, space),
            )?;
            if devices.is_empty() {
                return Ok(None);
            }
            // A device link shows only the house essentials that point to
            // one of the device's documents, not every essential of its
            // location (an alarm code next to the dishwasher is not the
            // dishwasher's business). A technician pass shows none.
            let essentials = if link.is_technician() {
                Vec::new()
            } else {
                ids(
                    conn,
                    "SELECT e.id FROM house_essentials e WHERE e.space_id = ?2 AND
                         e.document_id IN
                            (SELECT document_id FROM device_documents WHERE device_id = ?1)
                     ORDER BY e.sort, e.id",
                    (d, space),
                )?
            };
            (devices, essentials)
        }
        Target::Location(l) => {
            let tree = subtree(conn, l, space)?;
            if tree.is_empty() {
                return Ok(None);
            }
            let devices = ids(
                conn,
                &format!(
                    "SELECT id FROM devices WHERE space_id = ?1 AND {} ORDER BY name, id",
                    in_list("location_id", &tree)
                ),
                [space],
            )?;
            let essentials = ids(
                conn,
                &format!(
                    "SELECT id FROM house_essentials WHERE space_id = ?1 AND {}
                     ORDER BY sort, id",
                    in_list("location_id", &tree)
                ),
                [space],
            )?;
            (devices, essentials)
        }
        Target::Space(_) => (
            ids(
                conn,
                "SELECT id FROM devices WHERE space_id = ?1 ORDER BY name, id",
                [space],
            )?,
            ids(
                conn,
                "SELECT id FROM house_essentials WHERE space_id = ?1 ORDER BY sort, id",
                [space],
            )?,
        ),
    };
    let documents = if link.include_files {
        let hidden: Vec<String> = crate::lan::HIDDEN_DOC_TYPES
            .iter()
            .map(|t| format!("'{}'", t.as_str()))
            .collect();
        ids(
            conn,
            &format!(
                "SELECT d.id FROM documents d
                 WHERE d.space_id = ?1 AND d.kind = 'file' AND d.page_count IS NOT NULL
                   AND d.doc_type NOT IN ({hidden})
                   AND (d.id IN (SELECT document_id FROM device_documents WHERE {devs})
                        OR d.id IN (SELECT document_id FROM house_essentials WHERE {ess}))",
                hidden = hidden.join(","),
                devs = in_list("device_id", &devices),
                ess = in_list("id", &essentials),
            ),
            [space],
        )?
        .into_iter()
        .collect()
    } else {
        HashSet::new()
    };
    Ok(Some(Shared {
        link,
        devices,
        essentials,
        documents,
    }))
}

/// The stored photo a technician pass shows for `device`: its first
/// nameplate photo, else its device photo (as the claim pack
/// does).
pub fn nameplate_photo(conn: &Connection, device: i64) -> Result<Option<GuestPhoto>, ApiError> {
    let nameplate = manualhive_db::warranty::attachments(conn, device)?
        .into_iter()
        .find(|a| a.kind == manualhive_db::warranty::AttachmentKind::Nameplate)
        .map(|a| GuestPhoto {
            sha256: a.sha256,
            nameplate: true,
        });
    if nameplate.is_some() {
        return Ok(nameplate);
    }
    let d = manualhive_db::devices::get(conn, device)?;
    Ok(d.photo_sha256.map(|sha256| GuestPhoto {
        sha256,
        nameplate: false,
    }))
}

/// The photo a technician pass shows: the nameplate photo, else the
/// device photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestPhoto {
    pub sha256: String,
    /// A nameplate photo (else the device photo).
    pub nameplate: bool,
}

/// Longest side of a stored photo a technician pass decodes (pixels): what
/// uploads are scaled to. A larger stored image (one restored from another
/// installation's backup) is treated as no photo, before it is decoded.
pub const GUEST_PHOTO_MAX_SIDE: u32 = manualhive_ingest::nameplate::STORED_MAX_SIDE;
/// Largest stored photo file a technician pass reads (bytes): a
/// 3000-pixel JPEG as stored is a few MB at most.
pub const GUEST_PHOTO_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// `photo` with its stored file, only when that file may be served:
/// within [`GUEST_PHOTO_MAX_BYTES`] and, by its image header alone,
/// [`GUEST_PHOTO_MAX_SIDE`]. Reads no pixels. The file is
/// checked on a blocking thread, never while a database connection is held:
/// look the photo up with [`nameplate_photo`] first.
pub async fn servable_photo(
    store_dir: std::path::PathBuf,
    photo: GuestPhoto,
) -> Option<(GuestPhoto, std::path::PathBuf)> {
    tokio::task::spawn_blocking(move || {
        let path = manualhive_core::store::path_for(&store_dir, &photo.sha256)?;
        manualhive_ingest::nameplate::stored_photo_fits(
            &path,
            GUEST_PHOTO_MAX_SIDE,
            GUEST_PHOTO_MAX_BYTES,
        )
        .then_some((photo, path))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_long_random_and_checked() {
        let (a, ha) = new_secret();
        let (b, _) = new_secret();
        assert_ne!(a, b);
        assert_eq!(a.len(), SECRET_CHARS);
        assert_eq!(secret_hash(&a), Some(ha.clone()));
        assert_eq!(ha.len(), 64);
        assert!(!ha.contains(&a));
        for bad in [
            "",
            "short",
            &format!("{a}x"),
            &a.replace(&a[..1], "/"),
            "..%2F",
        ] {
            assert_eq!(secret_hash(bad), None, "{bad}");
        }
        let dotted: String = std::iter::repeat_n('.', SECRET_CHARS).collect();
        assert_eq!(secret_hash(&dotted), None);
    }

    #[test]
    fn clients_are_coarse() {
        let c = |ua: &str| coarse_client(Some(ua));
        assert_eq!(
            c("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0"),
            ("Firefox", "Linux")
        );
        assert_eq!(
            c(
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 \
               (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1"
            ),
            ("Safari", "iOS")
        );
        assert_eq!(
            c(
                "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) \
               Chrome/131.0.0.0 Mobile Safari/537.36"
            ),
            ("Chrome", "Android")
        );
        assert_eq!(
            c(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like \
               Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0"
            ),
            ("Edge", "Windows")
        );
        assert_eq!(
            c(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7) AppleWebKit/605.1.15 (KHTML, \
               like Gecko) Version/18.1 Safari/605.1.15"
            ),
            ("Safari", "macOS")
        );
        assert_eq!(c("curl/8.5.0"), ("Bot or script", "Other"));
        assert_eq!(coarse_client(None), ("Unknown", "Unknown"));
    }

    #[test]
    fn misses_are_limited_per_address() {
        let g = Guard::default();
        for _ in 0..MISSES_PER_WINDOW {
            assert!(g.limited("203.0.113.9").is_none());
            g.miss("203.0.113.9");
        }
        assert!(g.limited("203.0.113.9").is_some());
        assert!(g.limited("203.0.113.10").is_none());
        // IPv6 addresses share one counter per /64.
        for _ in 0..MISSES_PER_WINDOW {
            g.miss("2001:db8::1");
        }
        assert!(g.limited("2001:db8::ffff").is_some());
    }
}
