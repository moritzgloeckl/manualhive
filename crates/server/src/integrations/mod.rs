//! Paperless-ngx and Homebox: the household's other self-hosted
//! archives.
//!
//! - [`paperless`]: search the Paperless-ngx documents, import one (the
//!   original file through the normal store and ingest pipeline) or link it
//!   (a `paperless` document: Paperless's text for search, the file fetched
//!   on demand for viewing and kept in [`cache`]);
//! - [`homebox`]: list Homebox items, map them to device drafts and import
//!   their attachments.
//!
//! Every request goes through [`crate::fetch`] under the `integrations`
//! outbound switch (off by default) and is written to the outbound ledger.
//! The servers are admin-configured, so they may be on the home network,
//! origin-scoped: only hops on exactly the configured
//! origin may reach private addresses. Every request carries the API token
//! (or the Homebox sign-in), so none follows a redirect: a redirect to
//! another host is refused and the token never travels. Answers are capped
//! in size and time. The token is never returned, logged or put into an
//! error message ([`Server::scrub`]).

pub mod cache;
pub mod home_assistant;
pub mod homebox;
pub mod paperless;

use std::time::Duration;

use manualhive_db::Database;
use manualhive_db::outbound;
use reqwest::Url;
use serde_json::Value;

use crate::fetch::{self, AddrCheck, FetchError, Fetched, Ledger, Policy, Request};

/// Time for one API request, and for fetching a linked Paperless file
/// while someone waits for it in the viewer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Time for downloading an original file to import it (up to the upload
/// limit; the user asked for a copy and waits for the import).
pub const IMPORT_TIMEOUT: Duration = fetch::TOTAL_TIMEOUT;
/// Largest JSON answer read.
pub const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;

/// Why an integration call failed.
#[derive(Debug)]
pub enum Error {
    /// The `integrations` switch is off.
    Disabled,
    /// No server (or no token) configured.
    NotConfigured(&'static str),
    /// The server answered something unusable, refused, or a fetch failed
    /// (message scrubbed of the token and the URL's query).
    Upstream(String),
    /// A fetch failed in a way the API maps by itself (size, type, timeout),
    /// with a scrubbed message.
    Fetch(FetchError, String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Disabled => f.write_str(
                "the Paperless-ngx and Homebox integrations are switched off \
                 (outbound feature integrations)",
            ),
            Error::NotConfigured(m) => f.write_str(m),
            Error::Upstream(m) | Error::Fetch(_, m) => f.write_str(m),
        }
    }
}

/// A configured server: its base URL (with any path prefix, no trailing
/// slash) and the secret every request carries.
#[derive(Clone)]
pub struct Server {
    pub base: Url,
    /// The value scrubbed from every message (the token or password).
    pub secret: String,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("base", &self.base.as_str())
            .field("secret", &"…")
            .finish()
    }
}

impl Server {
    /// Parses an admin-entered base URL.
    pub fn new(base: &str, secret: String) -> Result<Server, Error> {
        let base = Url::parse(base.trim().trim_end_matches('/'))
            .map_err(|_| Error::NotConfigured("the server address is invalid"))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(Error::NotConfigured("the server address is invalid"));
        }
        Ok(Server { base, secret })
    }

    /// The configured origin (scheme, host, port).
    pub fn origin(&self) -> url::Origin {
        self.base.origin()
    }

    /// `base` + `path` (`path` starts with `/`) + query pairs.
    pub fn url(&self, path: &str, query: &[(&str, String)]) -> Result<Url, Error> {
        let mut s = self.base.as_str().trim_end_matches('/').to_owned();
        s.push_str(path);
        let mut url = Url::parse(&s).map_err(|_| Error::Upstream("invalid request URL".into()))?;
        if !query.is_empty() {
            let mut q = url.query_pairs_mut();
            for (k, v) in query {
                q.append_pair(k, v);
            }
        }
        Ok(url)
    }

    /// A message without the secret or the URL's query.
    pub fn scrub(&self, msg: &str, url: Option<&Url>) -> String {
        crate::notify::send::scrub(msg, Some(&self.secret), url)
    }
}

/// Everything a call needs besides the server.
#[derive(Clone)]
pub struct Ctx {
    pub db: Database,
    pub user_id: Option<i64>,
    /// The URL import setting; only matters for hops off the configured
    /// origin (there are none: no request follows a redirect).
    pub allow_private: bool,
    pub allow_aggregators: bool,
    /// The address policy ([`fetch::check_ip`] outside tests).
    pub check: AddrCheck,
    pub timeout: Duration,
    /// Largest file downloaded (the upload limit).
    pub max_file_bytes: u64,
    pub tmp_dir: std::path::PathBuf,
}

impl Ctx {
    pub(crate) fn ledger(&self) -> Ledger {
        Ledger {
            db: self.db.clone(),
            feature: outbound::INTEGRATIONS,
            user_id: self.user_id,
        }
    }

    fn policy(&self, max_bytes: u64, timeout: Duration) -> Policy {
        Policy {
            allow_private: self.allow_private,
            allow_aggregators: self.allow_aggregators,
            max_bytes,
            total_timeout: timeout,
        }
    }
}

/// One JSON request with `headers` (GET, or POST with `body`): never
/// redirected, origin-scoped LAN access, capped, logged.
pub async fn json(
    ctx: &Ctx,
    srv: &Server,
    url: Url,
    headers: Vec<(&'static str, String)>,
    body: Option<Value>,
) -> Result<Value, Error> {
    let mut req = Request::new("application/json", MAX_JSON_BYTES, true);
    req.check = ctx.check;
    req.headers = headers;
    req.body = body.map(|b| {
        (
            "application/json",
            serde_json::to_vec(&b).unwrap_or_default(),
        )
    });
    req.trusted = Some(srv.origin()).filter(url::Origin::is_tuple);
    let shown = url.clone();
    let read = fetch::read(
        &ctx.ledger(),
        &ctx.policy(MAX_JSON_BYTES, ctx.timeout),
        url,
        &req,
    )
    .await
    .map_err(|e| Error::Upstream(srv.scrub(&e.to_string(), Some(&shown))))?;
    serde_json::from_slice(&read.body)
        .map_err(|_| Error::Upstream("the server's answer is not valid JSON".into()))
}

/// Downloads a file with `headers` into the temporary directory (PDF or
/// supported image, at most the upload limit) within `timeout`: never
/// redirected, origin-scoped LAN access, logged.
pub async fn download(
    ctx: &Ctx,
    srv: &Server,
    url: Url,
    headers: &[(&'static str, String)],
    timeout: Duration,
) -> Result<Fetched, Error> {
    let origin = srv.origin();
    let trusted = Some(&origin).filter(|o| o.is_tuple());
    let shown = url.clone();
    fetch::fetch_with_headers(
        &ctx.ledger(),
        &ctx.policy(ctx.max_file_bytes, timeout),
        url,
        &ctx.tmp_dir,
        trusted,
        headers,
        ctx.check,
    )
    .await
    .map_err(|e| {
        let msg = srv.scrub(&e.to_string(), Some(&shown));
        Error::Fetch(e, msg)
    })
}

/// A string field (trimmed, non-empty).
pub(crate) fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The first `YYYY-MM-DD` of a date or date-time field; Go's zero time
/// (`0001-01-01`, Homebox's "unset") is none.
pub(crate) fn date(v: &Value, key: &str) -> Option<String> {
    let s = text(v, key)?;
    let d: String = s.chars().take(10).collect();
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    (ok && !d.starts_with("0001-")).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dates_and_urls() {
        let v = json!({"a": "2023-05-02T00:00:00Z", "b": "0001-01-01T00:00:00Z", "c": "soon", "d": "2024-02-29"});
        assert_eq!(date(&v, "a").as_deref(), Some("2023-05-02"));
        assert_eq!(date(&v, "b"), None);
        assert_eq!(date(&v, "c"), None);
        assert_eq!(date(&v, "d").as_deref(), Some("2024-02-29"));
        let srv = Server::new("http://paperless.lan:8000/sub/", "tok-123".into()).unwrap();
        let u = srv
            .url("/api/documents/", &[("query", "a b".into())])
            .unwrap();
        assert_eq!(
            u.as_str(),
            "http://paperless.lan:8000/sub/api/documents/?query=a+b"
        );
        assert_eq!(srv.scrub("bad tok-123 at x", None), "bad … at x");
        assert!(!format!("{srv:?}").contains("tok-123"));
        assert!(Server::new("ftp://x", String::new()).is_err());
    }
}
