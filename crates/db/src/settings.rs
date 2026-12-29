//! Key/value settings with JSON values (household languages, outbound feature
//! switches, public base URL, search schema version, ...).

use rusqlite::Connection;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{NOW_MS, Result, optional};

/// Key of the household languages (JSON array of ISO 639 codes), written at
/// setup, read by OCR and language detection.
pub const LANGUAGES: &str = "languages";

/// Key of the error-code rules version the stored codes were extracted with
/// (`manualhive_core::CODE_RULES_VERSION`, a number).
pub const CODE_RULES_VERSION: &str = "code_rules_version";

/// Key of the code-card extraction rules version the suggested code cards
/// were extracted with (`manualhive_ingest::codecards::CARD_RULES_VERSION`).
pub const CODE_CARD_RULES_VERSION: &str = "code_card_rules_version";

/// Key of this server's random instance id ([`instance_id`]).
pub const INSTANCE_ID: &str = "instance_id";

/// This server's instance id: 32 random hex digits, made on first use and
/// kept (the Home Assistant integration tells servers apart by it, so
/// one server added by IP address and by host name is one entry). A
/// restored backup keeps it.
pub fn instance_id(conn: &Connection) -> Result<String> {
    if let Some(id) = get::<String>(conn, INSTANCE_ID)? {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO settings (key, value)
         VALUES (?1, json_quote(lower(hex(randomblob(16)))))
         ON CONFLICT (key) DO NOTHING",
        [INSTANCE_ID],
    )?;
    Ok(get::<String>(conn, INSTANCE_ID)?.unwrap_or_default())
}

/// Replaces the instance id with a new random one and returns it:
/// for a backup restored onto a second server that should be a
/// separate entry in Home Assistant, not a copy of the first.
pub fn new_instance_id(conn: &Connection) -> Result<String> {
    conn.execute(
        "INSERT INTO settings (key, value)
         VALUES (?1, json_quote(lower(hex(randomblob(16)))))
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [INSTANCE_ID],
    )?;
    Ok(get::<String>(conn, INSTANCE_ID)?.unwrap_or_default())
}

/// Reads a setting; `None` when unset.
pub fn get<T: DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>> {
    let raw: Option<String> = optional(conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [key],
        |r| r.get(0),
    ))?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

/// Writes (inserts or replaces) a setting.
pub fn set<T: Serialize + ?Sized>(conn: &Connection, key: &str, value: &T) -> Result<()> {
    let json = serde_json::to_string(value)?;
    conn.execute(
        &format!(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = {NOW_MS}"
        ),
        (key, json),
    )?;
    Ok(())
}

/// Removes a setting; returns whether it existed.
pub fn delete(conn: &Connection, key: &str) -> Result<bool> {
    Ok(conn.execute("DELETE FROM settings WHERE key = ?1", [key])? == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let conn = crate::open_in_memory().unwrap();
        assert_eq!(get::<Vec<String>>(&conn, "languages").unwrap(), None);
        set(&conn, "languages", &["de", "en"]).unwrap();
        set(&conn, "languages", &["de", "en", "fr"]).unwrap();
        assert_eq!(
            get::<Vec<String>>(&conn, "languages").unwrap().unwrap(),
            ["de", "en", "fr"]
        );
        assert!(get::<bool>(&conn, "languages").is_err());
        assert!(delete(&conn, "languages").unwrap());
        assert!(!delete(&conn, "languages").unwrap());
    }

    #[test]
    fn instance_id_is_random_and_kept() {
        let a = crate::open_in_memory().unwrap();
        let b = crate::open_in_memory().unwrap();
        let id = instance_id(&a).unwrap();
        assert_eq!(id.len(), 32, "{id}");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(instance_id(&a).unwrap(), id, "kept");
        assert_ne!(instance_id(&b).unwrap(), id, "another server, another id");
    }
}
