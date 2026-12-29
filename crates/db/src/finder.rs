//! Manual finder settings: the GS1 resolver for bare product
//! numbers, the brand adapters, the optional Manual Beagle server and the
//! optional EPREL lookup. Stored in `settings` (JSON). The two secrets, the
//! EPREL API key and the Manual Beagle token, are kept under their own keys
//! and are write-only: [`FinderSettings`] only says whether they are set.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{DbError, Result, settings};

/// Settings key of [`FinderSettings`].
pub const KEY: &str = "finder";
/// Settings key of the EPREL API key (a JSON string; never returned).
pub const EPREL_KEY: &str = "finder_eprel_key";
/// Settings key of the Manual Beagle token (a JSON string; never returned).
pub const BEAGLE_TOKEN: &str = "finder_beagle_token";

/// The GS1 resolver asked for bare GTINs (scanned Digital Link URIs go to
/// their own host).
pub const DEFAULT_GS1_RESOLVER: &str = "https://id.gs1.org";
/// The EPREL public API.
pub const DEFAULT_EPREL_URL: &str = "https://eprel.ec.europa.eu/api";

/// Most brand adapters.
pub const MAX_ADAPTERS: usize = 50;

/// A brand adapter: one URL built from brand and model that returns a PDF
/// for that model (a documentation portal's download link). Exactly one
/// request per search; nothing in an answer is followed except HTTP
/// redirects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    /// Shown with the result ("Example documentation portal").
    pub label: String,
    /// The brands it answers for (compared after `normalize_brand`); empty:
    /// every brand.
    #[serde(default)]
    pub brands: Vec<String>,
    /// URL template: `{model}` (as entered), `{model_key}` (upper case
    /// without spaces and separators), `{model_lower}` (`{model_key}` in
    /// lower case), `{model_base}` (`{model}` before a `/`), `{brand}`.
    /// At least one model placeholder.
    pub url: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// The finder's settings as stored and as the API returns them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FinderSettings {
    /// Base URL of the GS1 resolver for bare product numbers.
    pub gs1_resolver: String,
    pub adapters: Vec<Adapter>,
    /// Base URL of a Manual Beagle server (admin-configured; may be in the
    /// home network); `None`: not used.
    pub manual_beagle_url: Option<String>,
    /// Base URL of the EPREL API (admin-configured).
    pub eprel_url: String,
}

impl Default for FinderSettings {
    fn default() -> Self {
        FinderSettings {
            gs1_resolver: DEFAULT_GS1_RESOLVER.into(),
            adapters: Vec::new(),
            manual_beagle_url: None,
            eprel_url: DEFAULT_EPREL_URL.into(),
        }
    }
}

pub fn get(conn: &Connection) -> Result<FinderSettings> {
    Ok(settings::get(conn, KEY)?.unwrap_or_default())
}

pub fn set(conn: &Connection, s: &FinderSettings) -> Result<()> {
    if s.adapters.len() > MAX_ADAPTERS {
        return Err(DbError::Invalid(format!(
            "at most {MAX_ADAPTERS} brand adapters"
        )));
    }
    settings::set(conn, KEY, s)
}

/// A write-only secret: the stored value (for the finder itself only).
pub fn secret(conn: &Connection, key: &str) -> Result<Option<String>> {
    check_key(key)?;
    Ok(settings::get::<String>(conn, key)?.filter(|s| !s.is_empty()))
}

/// Stores (`Some`) or removes (`None`) a secret.
pub fn set_secret(conn: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    check_key(key)?;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => settings::set(conn, key, v),
        None => settings::delete(conn, key).map(|_| ()),
    }
}

fn check_key(key: &str) -> Result<()> {
    if key == EPREL_KEY || key == BEAGLE_TOKEN {
        Ok(())
    } else {
        Err(DbError::Invalid(format!("not a finder secret: {key}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_secrets() {
        let conn = crate::open_in_memory().unwrap();
        assert_eq!(get(&conn).unwrap(), FinderSettings::default());
        let mut s = FinderSettings {
            manual_beagle_url: Some("http://beagle.lan:8000".into()),
            ..Default::default()
        };
        s.adapters.push(Adapter {
            label: "Portal".into(),
            brands: vec!["Acme".into()],
            url: "https://docs.example/{model_key}.pdf".into(),
            enabled: true,
        });
        set(&conn, &s).unwrap();
        assert_eq!(get(&conn).unwrap(), s);
        s.adapters = vec![s.adapters[0].clone(); MAX_ADAPTERS + 1];
        assert!(set(&conn, &s).is_err());

        assert_eq!(secret(&conn, EPREL_KEY).unwrap(), None);
        set_secret(&conn, EPREL_KEY, Some(" k-123 ")).unwrap();
        assert_eq!(secret(&conn, EPREL_KEY).unwrap().as_deref(), Some("k-123"));
        set_secret(&conn, EPREL_KEY, Some("")).unwrap();
        assert_eq!(secret(&conn, EPREL_KEY).unwrap(), None);
        assert!(secret(&conn, "languages").is_err());
        assert!(set_secret(&conn, "languages", Some("x")).is_err());
    }
}
