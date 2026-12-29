//! A folder on a WebDAV server (Nextcloud, ownCloud, a NAS) as a sync
//! target: a small client for the six methods the sync needs.
//!
//! The server is the admin's choice and may be on the home network. Its
//! name is resolved once per run and every address vetted
//! ([`crate::fetch::vetted_addrs`]); the client only connects to those,
//! follows no redirect (the password never travels to another host) and
//! over plain `http://` only talks to home-network addresses. Every request
//! is written to the outbound ledger under `webdav_sync`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::StreamExt;
use manualhive_db::Database;
use manualhive_db::outbound::WEBDAV_SYNC;
use reqwest::{Method, StatusCode, Url, header};
use sha2::{Digest, Sha256};

use super::Entry;
use super::dav::decode_segment;
use super::sync::{Error, LIST, MAX_LIST_BYTES, Target};
use crate::fetch::{self, AddrCheck, Hop, Ledger};
use crate::ownership::names::url_segment;

/// Time for one request without a file.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Time for sending or reading one file.
const FILE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// Largest folder listing read.
const MAX_LISTING: u64 = 16 * 1024 * 1024;
const MAX_NODES: u32 = 1_000_000;

const PROPFIND: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:getcontentlength/></D:prop></D:propfind>"#;

/// The address rule for a password over plain `http://`.
fn home_only(ip: IpAddr, allow_private: bool) -> Result<(), &'static str> {
    fetch::check_home_only(ip, allow_private)
        .map_err(|_| "not a home-network address (use https:// outside your home network)")
}

/// What a listing says about one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Dir,
    File(u64),
}

pub(super) struct Remote {
    base: Url,
    client: reqwest::Client,
    auth: Option<header::HeaderValue>,
    secret: Option<String>,
    ledger: Ledger,
    /// Folders known to exist.
    dirs: Mutex<HashSet<String>>,
}

fn stop(msg: impl Into<String>) -> Error {
    Error::Stop(msg.into())
}

/// The statuses a request may answer with, and the most bytes read of it.
struct Expect(&'static [u16], u64);

impl Remote {
    /// Connects to the folder at `base` and makes it when only the folder
    /// itself is missing.
    pub(super) async fn open(
        db: Database,
        base: &str,
        username: Option<&str>,
        password: Option<String>,
    ) -> Result<Remote, Error> {
        let base = Url::parse(&format!("{}/", base.trim_end_matches('/')))
            .map_err(|_| stop("the WebDAV address is not valid"))?;
        let check: AddrCheck = match base.scheme() {
            "https" => fetch::check_ip,
            "http" => home_only,
            _ => return Err(stop("the WebDAV address must be http:// or https://")),
        };
        let ledger = Ledger {
            db,
            feature: WEBDAV_SYNC,
            user_id: None,
        };
        let (started, started_ms) = (Instant::now(), manualhive_db::now_ms());
        let addrs = match fetch::vetted_addrs(&base, true, check).await {
            Ok(a) => a,
            Err(e) => {
                if matches!(base.host(), Some(url::Host::Domain(_))) {
                    ledger
                        .log(Hop {
                            method: "PROPFIND",
                            url: &base,
                            started,
                            started_ms,
                            status: None,
                            bytes: None,
                            error: Some(e.to_string()),
                        })
                        .await;
                }
                return Err(stop(e.to_string()));
            }
        };
        let client =
            fetch::pinned_client(&base, &addrs, FILE_TIMEOUT).map_err(|e| stop(e.to_string()))?;
        let auth = match (username, &password) {
            (None, None) => None,
            (u, p) => {
                let pair = format!("{}:{}", u.unwrap_or(""), p.as_deref().unwrap_or(""));
                let v = format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(pair)
                );
                let mut v = header::HeaderValue::from_str(&v)
                    .map_err(|_| stop("the user name or password is not valid"))?;
                v.set_sensitive(true);
                Some(v)
            }
        };
        let this = Remote {
            base,
            client,
            auth,
            secret: password.filter(|p| !p.is_empty()),
            ledger,
            dirs: Mutex::default(),
        };
        if this.listing("").await?.is_none() {
            this.mkcol("").await?;
        }
        Ok(this)
    }

    /// The address of `path` (`dir`: with a trailing slash).
    fn url(&self, path: &str, dir: bool) -> Result<Url, Error> {
        let mut s = self.base.as_str().to_owned();
        for (i, seg) in path.split('/').filter(|s| !s.is_empty()).enumerate() {
            if i > 0 {
                s.push('/');
            }
            s.push_str(&url_segment(seg));
        }
        if dir && !s.ends_with('/') {
            s.push('/');
        }
        Url::parse(&s).map_err(|_| Error::File("the name is not valid in an address".into()))
    }

    fn scrub(&self, msg: &str) -> String {
        crate::notify::send::scrub(msg, self.secret.as_deref(), None)
    }

    /// Sends one request and reads at most `max` bytes of the answer into
    /// `sink`. Statuses the caller does not expect are errors.
    async fn send(
        &self,
        method: &'static str,
        url: Url,
        timeout: Duration,
        prepare: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
        Expect(expected, max): Expect,
        mut sink: impl FnMut(&[u8]),
    ) -> Result<StatusCode, Error> {
        let (started, started_ms) = (Instant::now(), manualhive_db::now_ms());
        let hop = |status: Option<StatusCode>, bytes: u64, error: Option<String>| Hop {
            method,
            url: &url,
            started,
            started_ms,
            status: status.map(|s| s.as_u16()),
            bytes: Some(bytes),
            error,
        };
        let verb = Method::from_bytes(method.as_bytes()).map_err(|e| stop(e.to_string()))?;
        let mut req = self.client.request(verb, url.clone()).timeout(timeout);
        if let Some(auth) = &self.auth {
            req = req.header(header::AUTHORIZATION, auth.clone());
        }
        let resp = match prepare(req).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = self.scrub(&fetch::describe(&e));
                self.ledger.log(hop(None, 0, Some(msg.clone()))).await;
                return Err(stop(format!("cannot reach the WebDAV server: {msg}")));
            }
        };
        let status = resp.status();
        let mut read = 0u64;
        let mut failed = None;
        if status.is_success() {
            let mut body = resp.bytes_stream();
            while let Some(chunk) = body.next().await {
                match chunk {
                    Ok(c) => {
                        read += c.len() as u64;
                        if read > max {
                            failed = Some("the WebDAV server's answer is too large".to_owned());
                            break;
                        }
                        sink(&c);
                    }
                    Err(e) => {
                        failed = Some(self.scrub(&fetch::describe(&e)));
                        break;
                    }
                }
            }
        }
        self.ledger
            .log(hop(Some(status), read, failed.clone()))
            .await;
        if let Some(why) = failed {
            return Err(stop(why));
        }
        if expected.contains(&status.as_u16()) {
            return Ok(status);
        }
        Err(match status.as_u16() {
            401 => stop("the WebDAV server refused the user name or password (401)"),
            300..=399 => stop(format!(
                "the WebDAV server answered {status}, a redirect. Enter the address it redirects \
                 to; redirects are not followed so that the password stays with this server"
            )),
            429 | 502..=504 => stop(format!("the WebDAV server answered {status}")),
            507 => stop("the WebDAV server has no space left (507)"),
            _ => Error::File(format!("the WebDAV server answered {status} to {method}")),
        })
    }

    /// The entries of the folder `dir`; `None` when there is no such folder.
    async fn listing(&self, dir: &str) -> Result<Option<HashMap<String, Item>>, Error> {
        let mut body = Vec::new();
        let status = self
            .send(
                "PROPFIND",
                self.url(dir, true)?,
                TIMEOUT,
                |r| {
                    r.header("Depth", "1")
                        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                        .body(PROPFIND)
                },
                Expect(&[207, 404], MAX_LISTING),
                |c| body.extend_from_slice(c),
            )
            .await
            .map_err(|e| match e {
                // A folder that cannot be listed: nothing here can work.
                Error::File(m) => Error::Stop(format!("{m}. Is this the address of a folder?")),
                e => e,
            })?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let xml = String::from_utf8(body)
            .map_err(|_| stop("the WebDAV server's folder listing cannot be read"))?;
        let items = parse_listing(&xml)
            .ok_or_else(|| stop("the WebDAV server's folder listing cannot be read"))?;
        self.known().insert(dir.to_owned());
        Ok(Some(items))
    }

    fn known(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.dirs.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn mkcol(&self, dir: &str) -> Result<(), Error> {
        // 405: it is there already.
        self.send(
            "MKCOL",
            self.url(dir, true)?,
            TIMEOUT,
            |r| r,
            Expect(&[200, 201, 204, 405], MAX_LISTING),
            |_| {},
        )
        .await?;
        self.known().insert(dir.to_owned());
        Ok(())
    }
}

/// The children of a depth-1 listing. The folder itself is in it too: the
/// entry with the shortest path.
fn parse_listing(xml: &str) -> Option<HashMap<String, Item>> {
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
    };
    let doc = roxmltree::Document::parse_with_options(xml, opts).ok()?;
    let dav = |n: &roxmltree::Node<'_, '_>, name: &str| n.has_tag_name(("DAV:", name));
    if !dav(&doc.root_element(), "multistatus") {
        return None;
    }
    let mut found: Vec<(usize, String, Item)> = Vec::new();
    for r in doc.root_element().children().filter(|n| dav(n, "response")) {
        let href = r.children().find(|n| dav(n, "href"))?.text()?.trim();
        // An absolute address or a path; only the path counts.
        let path = match href.split_once("://") {
            Some((_, rest)) => rest.split_once('/').map_or("", |(_, p)| p),
            None => href,
        };
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let name = segs
            .last()
            .map_or(Some(String::new()), |s| decode_segment(s))?;
        let item = if r.descendants().any(|n| dav(&n, "collection")) {
            Item::Dir
        } else {
            Item::File(
                r.descendants()
                    .find(|n| dav(n, "getcontentlength"))
                    .and_then(|n| n.text()?.trim().parse().ok())
                    .unwrap_or(u64::MAX),
            )
        };
        found.push((segs.len(), name, item));
    }
    let own = found.iter().map(|(depth, ..)| *depth).min()?;
    Some(
        found
            .into_iter()
            .filter(|(depth, ..)| *depth == own + 1)
            .map(|(_, name, item)| (name, item))
            .collect(),
    )
}

/// Every folder above `path`, top first.
fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

impl Target for Remote {
    async fn list(&self) -> Result<Option<Vec<u8>>, Error> {
        let mut out = Vec::new();
        let status = self
            .send(
                "GET",
                self.url(LIST, false)?,
                TIMEOUT,
                |r| r,
                Expect(&[200, 404], MAX_LIST_BYTES),
                |c| out.extend_from_slice(c),
            )
            .await
            .map_err(|e| stop(e.to_string()))?;
        Ok((status != StatusCode::NOT_FOUND).then_some(out))
    }

    async fn save_list(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.send(
            "PUT",
            self.url(LIST, false)?,
            TIMEOUT,
            |r| {
                r.header(header::CONTENT_TYPE, "application/json")
                    .body(bytes)
            },
            Expect(&[200, 201, 204], MAX_LISTING),
            |_| {},
        )
        .await
        .map(|_| ())
        .map_err(|e| stop(format!("cannot write to the folder: {e}")))
    }

    async fn sizes(&self, paths: &[&str]) -> Result<HashMap<String, u64>, Error> {
        let mut by_dir: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for path in paths {
            let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
            by_dir.entry(dir).or_default().push(path);
        }
        let mut tops: HashMap<&str, bool> = HashMap::new();
        let mut out = HashMap::new();
        for (dir, paths) in by_dir {
            // A new room: one question instead of one per device in it.
            if let Some((top, _)) = dir.split_once('/') {
                let there = match tops.get(top) {
                    Some(there) => *there,
                    None => {
                        let there = self.listing(top).await?.is_some();
                        tops.insert(top, there);
                        there
                    }
                };
                if !there {
                    continue;
                }
            }
            let Some(items) = self.listing(dir).await? else {
                continue;
            };
            for path in paths {
                let name = path.rsplit_once('/').map_or(path, |(_, n)| n);
                match items.get(name) {
                    Some(Item::File(size)) => out.insert(path.to_owned(), *size),
                    Some(Item::Dir) => out.insert(path.to_owned(), u64::MAX),
                    None => None,
                };
            }
        }
        Ok(out)
    }

    async fn sha256(&self, path: &str) -> Result<String, Error> {
        let mut h = Sha256::new();
        self.send(
            "GET",
            self.url(path, false)?,
            FILE_TIMEOUT,
            |r| r,
            Expect(&[200], u64::MAX),
            |c| h.update(c),
        )
        .await?;
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    async fn put(&self, path: &str, entry: &Entry) -> Result<(), Error> {
        for dir in parents(path) {
            if !self.known().contains(dir) {
                self.mkcol(dir).await?;
            }
        }
        let file = tokio::fs::File::open(&entry.path)
            .await
            .map_err(|e| Error::File(e.to_string()))?;
        let len = file
            .metadata()
            .await
            .map_err(|e| Error::File(e.to_string()))?
            .len();
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
        self.send(
            "PUT",
            self.url(path, false)?,
            FILE_TIMEOUT,
            |r| {
                r.header(header::CONTENT_TYPE, entry.mime.as_str())
                    .header(header::CONTENT_LENGTH, len)
                    .body(body)
            },
            Expect(&[200, 201, 204], MAX_LISTING),
            |_| {},
        )
        .await
        .map(|_| ())
    }

    async fn remove(&self, path: &str, _size: u64) -> Result<(), Error> {
        self.send(
            "DELETE",
            self.url(path, false)?,
            TIMEOUT,
            |r| r,
            Expect(&[200, 204, 404], MAX_LISTING),
            |_| {},
        )
        .await
        .map(|_| ())
    }

    async fn remove_empty_dir(&self, dir: &str) -> Result<(), Error> {
        // DELETE takes everything below with it, so look first.
        match self.listing(dir).await? {
            Some(items) if items.is_empty() => {}
            _ => return Ok(()),
        }
        self.known().remove(dir);
        self.send(
            "DELETE",
            self.url(dir, true)?,
            TIMEOUT,
            |r| r,
            Expect(&[200, 204, 404], MAX_LISTING),
            |_| {},
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_of_different_servers() {
        // Nextcloud: paths, percent-encoded, props split by status.
        let nc = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
 <d:response><d:href>/remote.php/dav/files/me/Manuals/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:getcontentlength/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
 <d:response><d:href>/remote.php/dav/files/me/Manuals/K%c3%bcche/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <d:response><d:href>/remote.php/dav/files/me/Manuals/a%20b.pdf</d:href>
  <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>42</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;
        let items = parse_listing(nc).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items["Küche"], Item::Dir);
        assert_eq!(items["a b.pdf"], Item::File(42));
        // Apache with the folder at the server's root, absolute addresses.
        let root = r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>http://nas/</D:href></D:response>
<D:response><D:href>http://nas/x.pdf</D:href></D:response></D:multistatus>"#;
        assert_eq!(parse_listing(root).unwrap()["x.pdf"], Item::File(u64::MAX));
        assert!(parse_listing("<html/>").is_none());
        assert!(
            parse_listing("<!DOCTYPE a [<!ENTITY b 'c'>]><D:multistatus xmlns:D='DAV:'/>")
                .is_none()
        );
    }

    #[test]
    fn folders_above_a_path() {
        assert_eq!(parents("a/b/c.pdf").collect::<Vec<_>>(), ["a", "a/b"]);
    }
}
