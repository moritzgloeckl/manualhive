//! The outbound request ledger (every request Manual Hive makes to another
//! host) and the per-feature switches that allow or forbid such requests.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, Result, settings};

/// Features that make outbound requests: (name, enabled by default).
/// `url_import`, `notifications`, `email_import`, `finder`, `link_check`,
/// `sign_in`, `integrations`, `recall`, `ai` and `webdav_sync` exist so far. Notifications, e-mail import
/// and the WebDAV sync only reach servers an admin configured, so their switches are on by default.
pub const FEATURES: &[(&str, bool)] = &[
    ("url_import", true),
    ("notifications", true),
    ("email_import", true),
    ("finder", false),
    ("link_check", false),
    ("sign_in", true),
    ("integrations", false),
    ("recall", false),
    ("ai", false),
    ("webdav_sync", true),
];

/// The URL import feature.
pub const URL_IMPORT: &str = "url_import";

/// Notifications and webhooks.
pub const NOTIFICATIONS: &str = "notifications";

/// E-mail import over IMAP. PDF links found in mails go through
/// [`URL_IMPORT`] and its rules.
pub const EMAIL_IMPORT: &str = "email_import";

/// The manual finder: GS1 resolvers, brand adapters, Manual
/// Beagle, EPREL. Off by default (it asks third parties about your
/// devices); the downloads it proposes go through [`URL_IMPORT`].
pub const FINDER: &str = "finder";

/// The provenance and link-rot watch: a polite periodic check of
/// each document's source URL. Off by default (it contacts the sites your
/// manuals came from); with it off the instance stays offline.
pub const LINK_CHECK: &str = "link_check";

/// OIDC sign-in: discovery, keys and the token endpoint of the
/// identity provider an admin configured. On by default (it only reaches
/// that server, and only when OIDC sign-in is set up).
pub const SIGN_IN: &str = "sign_in";

/// Paperless-ngx and Homebox: searching, linking and importing
/// from the servers an admin configured. Off by default (nothing leaves
/// the instance until the admin opts in).
pub const INTEGRATIONS: &str = "integrations";

/// Recall alerts: the weekly download of the US CPSC and EU
/// Safety Gate recall lists, matched with the devices locally (nothing
/// about a device is sent). Off by default.
pub const RECALL: &str = "recall";

/// AI features: calls to the AI providers an admin configured. Off
/// by default; with it off no AI worker runs and no provider is contacted.
pub const AI: &str = "ai";

/// The PDF folder pushed to a WebDAV server an admin configured. On by
/// default (it only reaches that server, and only once one is set up).
pub const WEBDAV_SYNC: &str = "webdav_sync";

/// The Home Assistant app's discovery calls to the Supervisor:
/// logged under this name, but not a switch of [`FEATURES`]: they happen
/// only inside the app, and the app option `assist_discovery` is their
/// switch.
pub const HA_APP: &str = "ha_app";

/// Settings key of the switches (JSON object `{feature: bool}`; missing
/// features take their default).
pub const FEATURES_KEY: &str = "outbound_features";

/// Settings key: whether URL imports may reach private, loopback and
/// link-local addresses (JSON bool, default false).
pub const ALLOW_PRIVATE_KEY: &str = "allow_private_network_imports";

/// Whether `feature` may make outbound requests.
pub fn feature_enabled(conn: &Connection, feature: &str) -> Result<bool> {
    let default = FEATURES
        .iter()
        .find(|(f, _)| *f == feature)
        .map(|(_, d)| *d)
        .ok_or_else(|| DbError::Invalid(format!("unknown outbound feature {feature:?}")))?;
    let map: Option<serde_json::Map<String, serde_json::Value>> =
        settings::get(conn, FEATURES_KEY)?;
    Ok(map
        .and_then(|m| m.get(feature).and_then(serde_json::Value::as_bool))
        .unwrap_or(default))
}

/// All switches with their effective values, in [`FEATURES`] order.
pub fn features(conn: &Connection) -> Result<Vec<(String, bool)>> {
    FEATURES
        .iter()
        .map(|(f, _)| Ok(((*f).to_owned(), feature_enabled(conn, f)?)))
        .collect()
}

/// Sets switches (unknown feature names are rejected).
pub fn set_features(conn: &Connection, changes: &[(String, bool)]) -> Result<()> {
    let mut map: serde_json::Map<String, serde_json::Value> =
        settings::get(conn, FEATURES_KEY)?.unwrap_or_default();
    for (f, on) in changes {
        if !FEATURES.iter().any(|(k, _)| k == f) {
            return Err(DbError::Invalid(format!("unknown outbound feature {f:?}")));
        }
        map.insert(f.clone(), serde_json::Value::Bool(*on));
    }
    settings::set(conn, FEATURES_KEY, &map)
}

/// Settings key: whether URL imports may fetch from manual aggregator
/// sites (JSON bool, default true: personal self-hosted use, the operator
/// is responsible; admins can switch it off).
pub const ALLOW_AGGREGATORS_KEY: &str = "allow_aggregator_imports";

pub fn allow_aggregators(conn: &Connection) -> Result<bool> {
    Ok(settings::get(conn, ALLOW_AGGREGATORS_KEY)?.unwrap_or(true))
}

pub fn set_allow_aggregators(conn: &Connection, on: bool) -> Result<()> {
    settings::set(conn, ALLOW_AGGREGATORS_KEY, &on)
}

pub fn allow_private(conn: &Connection) -> Result<bool> {
    Ok(settings::get(conn, ALLOW_PRIVATE_KEY)?.unwrap_or(false))
}

pub fn set_allow_private(conn: &Connection, on: bool) -> Result<()> {
    settings::set(conn, ALLOW_PRIVATE_KEY, &on)
}

/// One logged request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundRequest {
    pub id: i64,
    pub feature: String,
    pub method: String,
    pub host: String,
    /// `scheme://host[:port]/path`, never the query string or fragment.
    pub url: Option<String>,
    pub status: Option<i64>,
    pub error: Option<String>,
    pub bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    pub user_id: Option<i64>,
    /// ms since epoch
    pub started_at: i64,
}

/// A request to log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewOutbound {
    pub feature: String,
    pub method: String,
    pub host: String,
    pub url: Option<String>,
    pub status: Option<i64>,
    pub error: Option<String>,
    pub bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    pub user_id: Option<i64>,
    pub started_at: i64,
}

const COLS: &str =
    "id, feature, method, host, url, status, error, bytes, duration_ms, user_id, started_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<OutboundRequest> {
    Ok(OutboundRequest {
        id: r.get(0)?,
        feature: r.get(1)?,
        method: r.get(2)?,
        host: r.get(3)?,
        url: r.get(4)?,
        status: r.get(5)?,
        error: r.get(6)?,
        bytes: r.get(7)?,
        duration_ms: r.get(8)?,
        user_id: r.get(9)?,
        started_at: r.get(10)?,
    })
}

/// Longest error text kept.
const MAX_ERROR: usize = 500;

pub fn record(conn: &Connection, e: &NewOutbound) -> Result<i64> {
    let error = e
        .error
        .as_deref()
        .map(|s| s.chars().take(MAX_ERROR).collect::<String>());
    conn.execute(
        "INSERT INTO outbound_requests
             (feature, method, host, url, status, error, bytes, duration_ms, user_id, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            e.feature,
            e.method,
            e.host,
            e.url,
            e.status,
            error,
            e.bytes,
            e.duration_ms,
            e.user_id,
            e.started_at,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Newest first; `before` is an id cursor (entries with a smaller id),
/// `feature` filters.
pub fn list(
    conn: &Connection,
    limit: usize,
    before: Option<i64>,
    feature: Option<&str>,
) -> Result<Vec<OutboundRequest>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM outbound_requests
         WHERE (?1 IS NULL OR id < ?1) AND (?2 IS NULL OR feature = ?2)
         ORDER BY id DESC LIMIT ?3"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![before, feature, limit], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_and_ledger() {
        let conn = crate::open_in_memory().unwrap();
        assert!(feature_enabled(&conn, URL_IMPORT).unwrap());
        assert!(!feature_enabled(&conn, "finder").unwrap());
        assert!(feature_enabled(&conn, "nope").is_err());
        set_features(&conn, &[(URL_IMPORT.into(), false)]).unwrap();
        assert!(!feature_enabled(&conn, URL_IMPORT).unwrap());
        assert!(set_features(&conn, &[("nope".into(), true)]).is_err());
        assert_eq!(features(&conn).unwrap().len(), FEATURES.len());
        assert!(!allow_private(&conn).unwrap());
        set_allow_private(&conn, true).unwrap();
        assert!(allow_private(&conn).unwrap());

        for i in 0..5 {
            record(
                &conn,
                &NewOutbound {
                    feature: URL_IMPORT.into(),
                    method: "GET".into(),
                    host: format!("h{i}.example"),
                    error: Some("x".repeat(2000)),
                    started_at: 1000 + i,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let page = list(&conn, 2, None, None).unwrap();
        assert_eq!(
            page.iter().map(|r| r.host.as_str()).collect::<Vec<_>>(),
            ["h4.example", "h3.example"]
        );
        assert_eq!(page[0].error.as_ref().unwrap().len(), MAX_ERROR);
        let next = list(&conn, 10, Some(page[1].id), None).unwrap();
        assert_eq!(next.len(), 3);
        assert!(list(&conn, 10, None, Some("ai")).unwrap().is_empty());
    }
}
