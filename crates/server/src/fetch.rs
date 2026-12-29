//! Outbound HTTP for URL import, with SSRF protection and the outbound
//! request ledger.
//!
//! For every hop (the URL and each redirect, at most [`MAX_REDIRECTS`]):
//! - only `http`/`https`, no credentials in the URL;
//! - aggregator sites (ManualsLib & co.) are allowed by default (personal
//!   self-hosted use; the operator is responsible) and refused by name when
//!   the admin setting `allow_aggregator_imports` is off.
//!   Only the one user-triggered request (and its redirects) is made: no
//!   crawling, no following links in web pages;
//! - the host name is resolved here and every address is vetted
//!   ([`check_ip`]); the HTTP client is then pinned to the vetted addresses,
//!   so a second DNS answer (DNS rebinding) can never redirect the
//!   connection. Loopback, private, link-local, CGNAT, unique-local and
//!   IPv4-mapped/translated addresses are refused unless the admin setting
//!   `allow_private_network_imports` is on; unspecified, multicast,
//!   broadcast, documentation and reserved ranges always are;
//! - no proxy (it would resolve names itself), no cookies, no automatic
//!   decompression, a named User-Agent, connect and total timeouts;
//! - the body streams into the temporary directory under the upload size
//!   limit and must start like a PDF or a supported image.
//!
//! Each hop that reached the network (a DNS lookup or a connection) is
//! written to `outbound_requests`: feature, method, host, URL without query,
//! status, bytes, duration and error.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use manualhive_core::store::FileKind;
use manualhive_db::Database;
use manualhive_db::outbound::{self, NewOutbound};
use reqwest::Url;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION};

use crate::store::{Received, Upload};

/// Redirects followed at most.
pub const MAX_REDIRECTS: usize = 5;
/// Connection timeout per hop.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// DNS lookup timeout per hop.
pub const DNS_TIMEOUT: Duration = Duration::from_secs(10);
/// Total time for one import (all hops, body included).
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

/// Aggregator domains (a subdomain counts too), refused when the setting
/// `allow_aggregator_imports` is off.
pub const AGGREGATOR_DOMAINS: &[&str] = &[
    "manualslib.com",
    "manualslib.de",
    "manuals.plus",
    "manualzz.com",
    "manua.ls",
    "manualsonline.com",
    "safe-manuals.com",
    "manualowl.com",
    "usermanual.wiki",
    "bedienungsanleitu.ng",
    "manualsbrain.com",
    "manualsdir.com",
    "manualsfile.com",
    "manualsearcher.com",
    "all-guidesbox.com",
    "manualslib.net",
    "manualsbase.com",
    "manualsnet.com",
    "libble.de",
    "libble.eu",
    "gebruikershandleiding.com",
    "modesdemploi.fr",
];

/// The answer when a link opens a web page (aggregators and manufacturer
/// sites alike): no link in the page is followed.
pub const HTML_PAGE: &str = "This link opens a web page, not a PDF. Open it, find the download \
                             link for the PDF and paste that link instead.";

pub fn user_agent() -> String {
    format!(
        "ManualHive/{} (self-hosted manual archive; URL import)",
        manualhive_core::VERSION
    )
}

/// Why a fetch failed. The API maps each to a status code.
#[derive(Debug)]
pub enum FetchError {
    /// Malformed or unsupported URL (400).
    InvalidUrl(String),
    /// Refused by policy: address range, aggregator when switched off (400).
    Blocked(String),
    /// Name resolution failed (502).
    Dns(String),
    /// Connection/protocol failure or an error status (502).
    Upstream(String),
    /// More than [`MAX_REDIRECTS`] redirects (502).
    TooManyRedirects,
    /// Over the size limit (413).
    TooLarge(u64),
    /// Not a PDF or supported image (415).
    Unsupported(String),
    /// Took too long (504).
    Timeout,
    /// Local failure (500).
    Internal(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::InvalidUrl(m)
            | FetchError::Blocked(m)
            | FetchError::Dns(m)
            | FetchError::Upstream(m)
            | FetchError::Unsupported(m)
            | FetchError::Internal(m) => f.write_str(m),
            FetchError::TooManyRedirects => {
                write!(f, "more than {MAX_REDIRECTS} redirects")
            }
            FetchError::TooLarge(limit) => write!(
                f,
                "the file exceeds the limit of {} MiB",
                limit / (1024 * 1024)
            ),
            FetchError::Timeout => write!(
                f,
                "the download took longer than {} s",
                TOTAL_TIMEOUT.as_secs()
            ),
        }
    }
}

impl std::error::Error for FetchError {}

/// What a fetch is allowed to do.
#[derive(Debug, Clone)]
pub struct Policy {
    pub allow_private: bool,
    /// Whether aggregator sites may be fetched ([`AGGREGATOR_DOMAINS`]).
    pub allow_aggregators: bool,
    pub max_bytes: u64,
    pub total_timeout: Duration,
}

/// A downloaded file, still in the temporary directory.
pub struct Fetched {
    pub received: Received,
    pub kind: FileKind,
    /// The URL the bytes came from (after redirects, without fragment).
    pub final_url: Url,
    /// From `Content-Disposition` or the last path segment.
    pub filename: Option<String>,
    /// The answer's `ETag` and `Last-Modified` (the source watch's
    /// baseline).
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Whether an address may be contacted; `Err` names the range.
pub fn check_ip(ip: IpAddr, allow_private: bool) -> Result<(), &'static str> {
    match ip {
        IpAddr::V4(v4) => check_v4(v4, allow_private),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                if !allow_private {
                    return Err("an IPv4-mapped IPv6 address");
                }
                return check_v4(v4, allow_private);
            }
            check_v6(v6, allow_private)
        }
    }
}

fn in_v4(ip: Ipv4Addr, net: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

fn check_v4(ip: Ipv4Addr, allow_private: bool) -> Result<(), &'static str> {
    let always: &[([u8; 4], u32, &'static str)] = &[
        ([0, 0, 0, 0], 8, "an unspecified (0.0.0.0/8) address"),
        ([224, 0, 0, 0], 4, "a multicast address"),
        ([240, 0, 0, 0], 4, "a reserved or broadcast address"),
        ([192, 0, 0, 0], 24, "an IETF protocol address"),
        ([192, 0, 2, 0], 24, "a documentation address"),
        ([198, 51, 100, 0], 24, "a documentation address"),
        ([203, 0, 113, 0], 24, "a documentation address"),
        ([198, 18, 0, 0], 15, "a benchmarking address"),
        // Cloud instance metadata (credentials!), even when private
        // network imports are allowed: AWS/GCP/Azure/OpenStack, Alibaba.
        ([169, 254, 169, 254], 32, "a cloud metadata address"),
        ([100, 100, 100, 200], 32, "a cloud metadata address"),
        // AWS ECS task credentials endpoint.
        ([169, 254, 170, 2], 32, "a cloud metadata address"),
    ];
    for (net, prefix, why) in always {
        if in_v4(ip, *net, *prefix) {
            return Err(why);
        }
    }
    if allow_private {
        return Ok(());
    }
    let private: &[([u8; 4], u32, &'static str)] = &[
        ([127, 0, 0, 0], 8, "a loopback address"),
        ([10, 0, 0, 0], 8, "a private address"),
        ([172, 16, 0, 0], 12, "a private address"),
        ([192, 168, 0, 0], 16, "a private address"),
        ([169, 254, 0, 0], 16, "a link-local address"),
        ([100, 64, 0, 0], 10, "a carrier-grade NAT address"),
    ];
    for (net, prefix, why) in private {
        if in_v4(ip, *net, *prefix) {
            return Err(why);
        }
    }
    Ok(())
}

fn in_v6(ip: Ipv6Addr, net: Ipv6Addr, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    (u128::from(ip) & mask) == (u128::from(net) & mask)
}

fn check_v6(ip: Ipv6Addr, allow_private: bool) -> Result<(), &'static str> {
    let net = |s: &str| s.parse::<Ipv6Addr>().expect("valid net");
    if ip.is_unspecified() {
        return Err("the unspecified address");
    }
    let always = [
        (net("ff00::"), 8, "a multicast address"),
        (net("2001:db8::"), 32, "a documentation address"),
        (net("100::"), 64, "a discard-only address"),
        (net("fd00:ec2::254"), 128, "a cloud metadata address"),
    ];
    for (n, prefix, why) in always {
        if in_v6(ip, n, prefix) {
            return Err(why);
        }
    }
    // An IPv4 address embedded by NAT64 (well-known 64:ff9b::/96, or a /96
    // inside the local-use 64:ff9b:1::/48 of RFC 8215) or the
    // IPv4-compatible form reaches that IPv4 host: its always-blocked ranges
    // apply too.
    if in_v6(ip, net("64:ff9b::"), 96)
        || in_v6(ip, net("64:ff9b:1::"), 48)
        || (in_v6(ip, net("::"), 96) && !ip.is_loopback())
    {
        let v4 = Ipv4Addr::from((u128::from(ip) & 0xffff_ffff) as u32);
        check_v4(v4, true)?;
    }
    // 6to4 (2002:V4ADDR::/48) embeds the IPv4 address in bits 16..48.
    if in_v6(ip, net("2002::"), 16) {
        let v4 = Ipv4Addr::from(((u128::from(ip) >> 80) & 0xffff_ffff) as u32);
        check_v4(v4, true)?;
    }
    // Teredo (2001::/32) carries the client's IPv4 address, inverted, in the
    // low 32 bits.
    if in_v6(ip, net("2001::"), 32) {
        let v4 = Ipv4Addr::from(!((u128::from(ip) & 0xffff_ffff) as u32));
        check_v4(v4, true)?;
    }
    if allow_private {
        return Ok(());
    }
    if ip.is_loopback() {
        return Err("a loopback address");
    }
    let private = [
        (net("fc00::"), 7, "a unique-local address"),
        (net("fe80::"), 10, "a link-local address"),
        (net("fec0::"), 10, "a site-local address"),
        (net("::"), 96, "an IPv4-compatible IPv6 address"),
        (net("64:ff9b::"), 96, "a NAT64 address"),
        (net("64:ff9b:1::"), 48, "a NAT64 address"),
        (net("2002::"), 16, "a 6to4 address"),
        (net("2001::"), 32, "a Teredo address"),
    ];
    for (n, prefix, why) in private {
        if in_v6(ip, n, prefix) {
            return Err(why);
        }
    }
    Ok(())
}

/// Whether `host` is (a subdomain of) an aggregator.
pub fn is_aggregator(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    AGGREGATOR_DOMAINS
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Parses and checks a URL for fetching (scheme, credentials, host).
pub fn parse_url(raw: &str, allow_aggregators: bool) -> Result<Url, FetchError> {
    let mut url = Url::parse(raw.trim())
        .map_err(|e| FetchError::InvalidUrl(format!("not a valid URL: {e}")))?;
    check_url(&url, allow_aggregators)?;
    url.set_fragment(None);
    Ok(url)
}

fn check_url(url: &Url, allow_aggregators: bool) -> Result<(), FetchError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FetchError::Blocked(format!(
            "only http and https URLs can be imported, not {}:",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::InvalidUrl(
            "URLs with a user name or password are not supported".into(),
        ));
    }
    let Some(host) = url.host_str().filter(|h| !h.is_empty()) else {
        return Err(FetchError::InvalidUrl("the URL has no host".into()));
    };
    if !allow_aggregators && is_aggregator(host) {
        return Err(FetchError::Blocked(format!(
            "{host} is a manual aggregator site; imports from aggregators are switched off \
             on this server. Download the file in your browser and upload it instead."
        )));
    }
    Ok(())
}

/// The URL as logged: no query, no fragment, no credentials.
pub fn ledger_url(url: &Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.to_string()
}

/// Writes ledger entries for one feature and user.
pub struct Ledger {
    pub db: Database,
    pub feature: &'static str,
    pub user_id: Option<i64>,
}

/// One hop's outcome for the ledger.
pub(crate) struct Hop<'a> {
    pub(crate) method: &'static str,
    pub(crate) url: &'a Url,
    pub(crate) started: Instant,
    pub(crate) started_ms: i64,
    pub(crate) status: Option<u16>,
    pub(crate) bytes: Option<u64>,
    pub(crate) error: Option<String>,
}

impl Ledger {
    /// Writes one ledger entry (also for requests made outside this module,
    /// such as the Home Assistant WebSocket session).
    pub(crate) async fn log(&self, hop: Hop<'_>) {
        let entry = NewOutbound {
            feature: self.feature.to_owned(),
            method: hop.method.into(),
            host: hop.url.host_str().unwrap_or("").to_owned(),
            url: Some(ledger_url(hop.url)),
            status: hop.status.map(i64::from),
            error: hop.error,
            bytes: hop.bytes.and_then(|b| i64::try_from(b).ok()),
            duration_ms: i64::try_from(hop.started.elapsed().as_millis()).ok(),
            user_id: self.user_id,
            started_at: hop.started_ms,
        };
        let db = self.db.clone();
        let res = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            outbound::record(&conn, &entry)
        })
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::error!("cannot write the outbound ledger: {e}"),
            Err(e) => tracing::error!("outbound ledger task failed: {e}"),
        }
    }
}

/// An address policy: [`check_ip`] (tests substitute their own).
pub type AddrCheck = fn(IpAddr, bool) -> Result<(), &'static str>;

/// Whether `ip` is a home-network address: the one
/// predicate behind "a key over plain `http://` stays at home", both when
/// the provider is saved ([`crate::ai::network`]: the `insecure_key`
/// refusal and the "Leaves your home network" label) and at connect time
/// ([`check_home_only`], after DNS pinning).
///
/// An explicit allowlist on the canonical address (an IPv4-mapped
/// `::ffff:a.b.c.d` is the IPv4 address): IPv4 loopback 127/8, private
/// 10/8, 172.16/12, 192.168/16 and link-local 169.254/16; IPv6 loopback
/// `::1`, unique-local `fc00::/7` and link-local `fe80::/10`. Everything
/// else is public, including carrier-grade NAT 100.64/10 (the ISP's
/// network) and every IPv6 form that carries an IPv4 address to
/// another network: IPv4-compatible `::a.b.c.d`, NAT64 (`64:ff9b::/96`,
/// `64:ff9b:1::/48`), 6to4 (`2002::/16`) and Teredo (`2001::/32`). This
/// says nothing about whether an address may be contacted at all: that is
/// [`check_ip`] (cloud metadata addresses are link-local, so "home" here,
/// but always refused there).
pub fn is_home_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => [
            ([127, 0, 0, 0], 8),
            ([10, 0, 0, 0], 8),
            ([172, 16, 0, 0], 12),
            ([192, 168, 0, 0], 16),
            ([169, 254, 0, 0], 16),
        ]
        .iter()
        .any(|(net, prefix)| in_v4(v4, *net, *prefix)),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || in_v6(v6, Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7)
                || in_v6(v6, Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10)
        }
    }
}

/// An [`AddrCheck`] for a secret that travels over plain `http://` and so
/// must stay inside the home network: the address must pass [`check_ip`]
/// with private networks allowed (never cloud metadata) and be a home
/// address ([`is_home_ip`]); a public address is refused even when the
/// host's name looks local (`nas.lan` resolving to a public address or to
/// `::ffff:` + a public IPv4 address). security review.
pub fn check_home_only(ip: IpAddr, _allow_private: bool) -> Result<(), &'static str> {
    check_ip(ip, true)?;
    if !is_home_ip(ip) {
        return Err(
            "a public address (an API key sent over plain http:// stays in the home network)",
        );
    }
    Ok(())
}

/// Resolves the hop's host and keeps only addresses `check` allows.
pub(crate) async fn vetted_addrs(
    url: &Url,
    allow_private: bool,
    check: AddrCheck,
) -> Result<Vec<SocketAddr>, FetchError> {
    let port = url
        .port_or_known_default()
        .ok_or_else(|| FetchError::InvalidUrl("the URL has no port".into()))?;
    let addrs: Vec<SocketAddr> = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        Some(url::Host::Domain(d)) => {
            let lookup = tokio::net::lookup_host((d.to_owned(), port));
            match tokio::time::timeout(DNS_TIMEOUT, lookup).await {
                Err(_) => return Err(FetchError::Dns(format!("looking up {d} timed out"))),
                Ok(Err(e)) => return Err(FetchError::Dns(format!("cannot resolve {d}: {e}"))),
                Ok(Ok(it)) => it.collect(),
            }
        }
        None => return Err(FetchError::InvalidUrl("the URL has no host".into())),
    };
    if addrs.is_empty() {
        return Err(FetchError::Dns(format!(
            "{} has no addresses",
            url.host_str().unwrap_or("")
        )));
    }
    let mut refused = None;
    let ok: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|a| match check(a.ip(), allow_private) {
            Ok(()) => true,
            Err(why) => {
                refused.get_or_insert((a.ip(), why));
                false
            }
        })
        .collect();
    if ok.is_empty() {
        let (ip, why) = refused.expect("some address was refused");
        // Only where the setting would actually help.
        let hint = if !allow_private && check(ip, true).is_ok() {
            " (an admin can allow private network imports in the settings)"
        } else {
            ""
        };
        return Err(FetchError::Blocked(format!(
            "{} resolves to {ip}, {why}; refusing to connect{hint}",
            url.host_str().unwrap_or("")
        )));
    }
    Ok(ok)
}

/// A client that only ever connects to `addrs` for this URL's host.
pub(crate) fn pinned_client(
    url: &Url,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client, FetchError> {
    pinned_client_as(url, addrs, timeout, &user_agent())
}

/// [`pinned_client`] with its own User-Agent.
pub(crate) fn pinned_client_as(
    url: &Url,
    addrs: &[SocketAddr],
    timeout: Duration,
    agent: &str,
) -> Result<reqwest::Client, FetchError> {
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent(agent)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .http1_only();
    if let Some(url::Host::Domain(d)) = url.host() {
        b = b.resolve_to_addrs(d, addrs);
    }
    b.build()
        .map_err(|e| FetchError::Internal(format!("cannot build the HTTP client: {e}")))
}

pub(crate) fn describe(e: &reqwest::Error) -> String {
    use std::error::Error;
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    msg
}

fn classify(e: &reqwest::Error) -> FetchError {
    if e.is_timeout() {
        FetchError::Timeout
    } else {
        FetchError::Upstream(format!("download failed: {}", describe(e)))
    }
}

/// `filename="…"` / `filename*=UTF-8''…` from a Content-Disposition value.
fn disposition_filename(v: &str) -> Option<String> {
    let mut plain = None;
    for part in v.split(';').map(str::trim) {
        let Some((k, val)) = part.split_once('=') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let val = val.trim().trim_matches('"');
                let enc = val.split_once("''").map_or(val, |(_, rest)| rest);
                return Some(percent_decode(enc));
            }
            "filename" => plain = Some(val.trim().trim_matches('"').to_owned()),
            _ => {}
        }
    }
    plain.filter(|s| !s.is_empty())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn url_filename(url: &Url) -> Option<String> {
    url.path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .map(percent_decode)
}

/// Downloads `url` (following vetted redirects) into the temporary
/// directory. Every network hop is written to the ledger.
pub async fn fetch(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    tmp_dir: &std::path::Path,
) -> Result<Fetched, FetchError> {
    fetch_checked(ledger, policy, url, tmp_dir, check_ip, None, &[]).await
}

/// [`fetch`] from an admin-configured server: hops on `trusted`'s
/// origin may reach private addresses; any other hop (a redirect to
/// another host) gets the normal rules of `policy`.
pub async fn fetch_trusted(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    tmp_dir: &std::path::Path,
    trusted: Option<&url::Origin>,
) -> Result<Fetched, FetchError> {
    fetch_checked(ledger, policy, url, tmp_dir, check_ip, trusted, &[]).await
}

/// [`fetch_trusted`] with extra request headers (an API token: the
/// Paperless-ngx and Homebox downloads). A request carrying headers never
/// follows a redirect, so the secret cannot travel to another host; `check`
/// is the address policy ([`check_ip`] outside tests).
pub async fn fetch_with_headers(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    tmp_dir: &std::path::Path,
    trusted: Option<&url::Origin>,
    headers: &[(&'static str, String)],
    check: AddrCheck,
) -> Result<Fetched, FetchError> {
    fetch_checked(ledger, policy, url, tmp_dir, check, trusted, headers).await
}

/// An answered request (after vetted redirects) whose body is not read yet.
struct Opened {
    resp: reqwest::Response,
    url: Url,
    method: &'static str,
    started: Instant,
    started_ms: i64,
}

/// How one request is sent (see [`open_with`]).
struct Send<'a> {
    accept: &'static str,
    headers: &'a [(&'static str, String)],
    /// A `POST` body with its content type; `None` sends a `GET`.
    body: Option<(&'static str, &'a [u8])>,
    /// Whether redirects are followed.
    follow: bool,
    /// An admin-configured server: hops on exactly this origin may
    /// reach private addresses. Every other hop, redirect targets included,
    /// gets the normal rules of the policy.
    trusted: Option<&'a url::Origin>,
    /// Send `HEAD` instead of `GET` (no body).
    head: bool,
    /// Send `DELETE` instead of `GET` (no body).
    delete: bool,
    /// Hand back any final status (304, 404, ...) instead of an error.
    any_status: bool,
    /// User-Agent instead of [`user_agent`].
    agent: Option<&'a str>,
}

/// Sends the GET request for `url`, following at most [`MAX_REDIRECTS`]
/// vetted redirects (each hop checked and logged), until a success status.
/// The final hop is logged by the caller once the body is read.
async fn open_checked(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    check: AddrCheck,
    accept: &'static str,
    trusted: Option<&url::Origin>,
    deadline: Instant,
) -> Result<Opened, FetchError> {
    let send = Send {
        accept,
        headers: &[],
        body: None,
        follow: true,
        trusted,
        head: false,
        delete: false,
        any_status: false,
        agent: None,
    };
    open_with(ledger, policy, url, check, &send, deadline).await
}

/// [`open_checked`] with extra request headers or a POST body. With
/// `follow` off a redirect is an error: requests carrying a secret header
/// never follow one (the secret must not travel to another host).
async fn open_with(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    check: AddrCheck,
    send: &Send<'_>,
    deadline: Instant,
) -> Result<Opened, FetchError> {
    let mut url = url;
    let mut redirects = 0;
    let method = if send.body.is_some() {
        "POST"
    } else if send.head {
        "HEAD"
    } else if send.delete {
        "DELETE"
    } else {
        "GET"
    };
    loop {
        check_url(&url, policy.allow_aggregators)?;
        let started = Instant::now();
        let started_ms = manualhive_db::now_ms();
        let hop = |status: Option<u16>, bytes: Option<u64>, error: Option<String>| Hop {
            method,
            url: &url,
            started,
            started_ms,
            status,
            bytes,
            error,
        };
        let allow_private =
            policy.allow_private || send.trusted.is_some_and(|o| *o == url.origin());
        let addrs = match vetted_addrs(&url, allow_private, check).await {
            Ok(a) => a,
            Err(e) => {
                // An IP literal refused before any packet left: nothing to log.
                let looked_up = matches!(url.host(), Some(url::Host::Domain(_)));
                if looked_up {
                    ledger.log(hop(None, None, Some(e.to_string()))).await;
                }
                return Err(e);
            }
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            ledger.log(hop(None, None, Some("timed out".into()))).await;
            return Err(FetchError::Timeout);
        }
        let client = match send.agent {
            Some(agent) => pinned_client_as(&url, &addrs, remaining, agent)?,
            None => pinned_client(&url, &addrs, remaining)?,
        };
        let mut req = match send.body {
            Some((content_type, body)) => client
                .post(url.clone())
                .header(CONTENT_TYPE, content_type)
                .body(body.to_vec()),
            None if send.head => client.head(url.clone()),
            None if send.delete => client.delete(url.clone()),
            None => client.get(url.clone()),
        }
        .header(reqwest::header::ACCEPT, send.accept);
        for (k, v) in send.headers {
            req = req.header(*k, v);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let err = classify(&e);
                ledger.log(hop(None, None, Some(err.to_string()))).await;
                return Err(err);
            }
        };
        let status = resp.status();
        // "Not Modified" answers a conditional request; it is no redirect.
        if send.any_status && status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(Opened {
                resp,
                url,
                method,
                started,
                started_ms,
            });
        }
        if status.is_redirection() && send.any_status && !send.follow {
            // The caller follows redirects itself (one hop at a time).
            return Ok(Opened {
                resp,
                url,
                method,
                started,
                started_ms,
            });
        }
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let Some(location) = location else {
                let err = FetchError::Upstream(format!("{status} without a Location header"));
                ledger
                    .log(hop(Some(status.as_u16()), Some(0), Some(err.to_string())))
                    .await;
                return Err(err);
            };
            if !send.follow {
                let err = FetchError::Upstream(format!(
                    "the server answered {status} (a redirect, not followed)"
                ));
                ledger
                    .log(hop(Some(status.as_u16()), Some(0), Some(err.to_string())))
                    .await;
                return Err(err);
            }
            ledger.log(hop(Some(status.as_u16()), Some(0), None)).await;
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(FetchError::TooManyRedirects);
            }
            let mut next = url
                .join(&location)
                .map_err(|e| FetchError::Upstream(format!("invalid redirect target: {e}")))?;
            next.set_fragment(None);
            url = next;
            continue;
        }
        if !status.is_success() && !send.any_status {
            let err = FetchError::Upstream(format!("the server answered {status}"));
            ledger
                .log(hop(Some(status.as_u16()), Some(0), Some(err.to_string())))
                .await;
            return Err(err);
        }
        return Ok(Opened {
            resp,
            url,
            method,
            started,
            started_ms,
        });
    }
}

async fn fetch_checked(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    tmp_dir: &std::path::Path,
    check: AddrCheck,
    trusted: Option<&url::Origin>,
    headers: &[(&'static str, String)],
) -> Result<Fetched, FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let send = Send {
        accept: "application/pdf, image/*;q=0.9, */*;q=0.5",
        headers,
        body: None,
        // A secret header never travels through a redirect.
        follow: headers.is_empty(),
        trusted,
        head: false,
        delete: false,
        any_status: false,
        agent: None,
    };
    let Opened {
        resp,
        url,
        method,
        started,
        started_ms,
    } = open_with(ledger, policy, url, check, &send, deadline).await?;
    let status = resp.status();
    let hop = |status: Option<u16>, bytes: Option<u64>, error: Option<String>| Hop {
        method,
        url: &url,
        started,
        started_ms,
        status,
        bytes,
        error,
    };
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_owned();
    let filename = resp
        .headers()
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(disposition_filename)
        .or_else(|| url_filename(&url));
    let header_text = |name: reqwest::header::HeaderName| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let etag = header_text(reqwest::header::ETAG);
    let last_modified = header_text(reqwest::header::LAST_MODIFIED);
    let declared: Option<u64> = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    if declared.is_some_and(|n| n > policy.max_bytes) {
        let err = FetchError::TooLarge(policy.max_bytes);
        ledger
            .log(hop(Some(status.as_u16()), Some(0), Some(err.to_string())))
            .await;
        return Err(err);
    }
    let mut up = Upload::new(tmp_dir)
        .await
        .map_err(|e| FetchError::Internal(format!("cannot create a temporary file: {e}")))?;
    let is_html = content_type.to_ascii_lowercase().contains("html");
    let unsupported = || {
        if is_html {
            FetchError::Unsupported(HTML_PAGE.into())
        } else {
            FetchError::Unsupported(format!(
                "the URL did not return a PDF, JPEG, PNG, WebP or TIFF file (Content-Type: {content_type})"
            ))
        }
    };
    let mut stream = resp.bytes_stream();
    let mut failure = None;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                failure = Some(classify(&e));
                break;
            }
        };
        if up.size() + chunk.len() as u64 > policy.max_bytes {
            failure = Some(FetchError::TooLarge(policy.max_bytes));
            break;
        }
        if let Err(e) = up.write(&chunk).await {
            failure = Some(FetchError::Internal(format!(
                "cannot write the download: {e}"
            )));
            break;
        }
        if up.early_kind() == Some(None) {
            failure = Some(unsupported());
            break;
        }
    }
    let bytes = up.size();
    if let Some(err) = failure {
        ledger
            .log(hop(
                Some(status.as_u16()),
                Some(bytes),
                Some(err.to_string()),
            ))
            .await;
        return Err(err);
    }
    let received = up
        .finish()
        .await
        .map_err(|e| FetchError::Internal(format!("cannot write the download: {e}")))?;
    let kind = match received.kind {
        Some(k) if received.size > 0 => k,
        _ => {
            let err = if received.size == 0 {
                FetchError::Unsupported("the URL returned an empty file".into())
            } else {
                unsupported()
            };
            ledger
                .log(hop(
                    Some(status.as_u16()),
                    Some(bytes),
                    Some(err.to_string()),
                ))
                .await;
            return Err(err);
        }
    };
    ledger
        .log(hop(Some(status.as_u16()), Some(bytes), None))
        .await;
    Ok(Fetched {
        received,
        kind,
        final_url: url,
        filename,
        etag,
        last_modified,
    })
}

/// One finder request: a JSON lookup or a probe of a file link.
pub struct Request {
    pub accept: &'static str,
    /// Extra headers (an API key). Requests with headers never follow
    /// redirects.
    pub headers: Vec<(&'static str, String)>,
    /// Most bytes read.
    pub max_bytes: u64,
    /// `true`: the whole body must fit in `max_bytes` (else
    /// [`FetchError::TooLarge`]); `false`: read at most `max_bytes` and
    /// stop (a probe of a file's first bytes).
    pub whole: bool,
    /// The address policy ([`check_ip`] outside tests).
    pub check: AddrCheck,
    /// A JSON or other body: the request is a `POST` (never redirected).
    pub body: Option<(&'static str, Vec<u8>)>,
    /// An admin-configured server: only hops on this origin may
    /// reach private addresses.
    pub trusted: Option<url::Origin>,
    /// User-Agent instead of [`user_agent`] (the recall check names
    /// itself).
    pub agent: Option<String>,
}

impl Request {
    /// A request with the production address policy.
    pub fn new(accept: &'static str, max_bytes: u64, whole: bool) -> Self {
        Request {
            accept,
            headers: Vec::new(),
            max_bytes,
            whole,
            check: check_ip,
            body: None,
            trusted: None,
            agent: None,
        }
    }
}

/// What a finder request read.
#[derive(Debug, Clone)]
pub struct Read {
    /// After redirects, without fragment.
    pub final_url: Url,
    pub status: u16,
    /// The `Content-Type` header.
    pub content_type: Option<String>,
    /// The `Content-Length` header.
    pub declared_size: Option<u64>,
    /// The body (all of it, or the first bytes of a probe).
    pub body: Vec<u8>,
}

/// Sends one GET with the same rules as [`fetch`] (vetted and logged hops,
/// redirects when no secret header is sent, timeouts) and reads the body
/// into memory, bounded by `req.max_bytes`.
pub async fn read(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    req: &Request,
) -> Result<Read, FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let send = Send {
        accept: req.accept,
        headers: &req.headers,
        body: req.body.as_ref().map(|(t, b)| (*t, b.as_slice())),
        follow: req.headers.is_empty() && req.body.is_none(),
        trusted: req.trusted.as_ref(),
        head: false,
        delete: false,
        any_status: false,
        agent: req.agent.as_deref(),
    };
    let Opened {
        resp,
        url,
        method,
        started,
        started_ms,
    } = open_with(ledger, policy, url, req.check, &send, deadline).await?;
    let status = resp.status();
    let hop = |bytes: Option<u64>, error: Option<String>| Hop {
        method,
        url: &url,
        started,
        started_ms,
        status: Some(status.as_u16()),
        bytes,
        error,
    };
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let declared_size: Option<u64> = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    if req.whole && declared_size.is_some_and(|n| n > req.max_bytes) {
        let err = FetchError::TooLarge(req.max_bytes);
        ledger.log(hop(Some(0), Some(err.to_string()))).await;
        return Err(err);
    }
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let err = classify(&e);
                ledger
                    .log(hop(Some(body.len() as u64), Some(err.to_string())))
                    .await;
                return Err(err);
            }
        };
        let room = req.max_bytes.saturating_sub(body.len() as u64) as usize;
        if chunk.len() > room {
            if req.whole {
                let err = FetchError::TooLarge(req.max_bytes);
                ledger
                    .log(hop(Some(body.len() as u64), Some(err.to_string())))
                    .await;
                return Err(err);
            }
            body.extend_from_slice(&chunk[..room]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    // Dropping the stream closes the connection of a probe.
    drop(stream);
    ledger.log(hop(Some(body.len() as u64), None)).await;
    Ok(Read {
        final_url: url,
        status: status.as_u16(),
        content_type,
        declared_size,
        body,
    })
}

/// One request of the link-rot watch: a `HEAD` or a ranged `GET`
/// with conditional headers. User-supplied URL: the normal address rules.
/// Redirects are not followed: a 3xx answer is handed back and the caller
/// decides (robots.txt and the host gap apply to every hop).
pub struct Probe<'a> {
    pub head: bool,
    /// Conditional and range headers (nothing secret: redirects are
    /// followed).
    pub headers: Vec<(&'static str, String)>,
    /// Most body bytes read (the rest is not downloaded).
    pub max_bytes: u64,
    pub check: AddrCheck,
    pub agent: &'a str,
    pub accept: &'static str,
}

/// What a probe got: the final status (any, 304 and 404 included), its
/// headers and the first body bytes.
#[derive(Debug, Clone)]
pub struct Probed {
    pub final_url: Url,
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

/// Sends one probe (see [`Probe`]): one hop, any status (redirects
/// included) is an answer; only transport failures and refused addresses
/// are errors.
pub async fn probe(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    req: &Probe<'_>,
) -> Result<Probed, FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let send = Send {
        accept: req.accept,
        headers: &req.headers,
        body: None,
        follow: false,
        trusted: None,
        head: req.head,
        delete: false,
        any_status: true,
        agent: Some(req.agent),
    };
    let Opened {
        resp,
        url,
        method,
        started,
        started_ms,
    } = open_with(ledger, policy, url, req.check, &send, deadline).await?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let mut body: Vec<u8> = Vec::new();
    let mut failure = None;
    if !req.head {
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(c) => {
                    let room = req.max_bytes.saturating_sub(body.len() as u64) as usize;
                    body.extend_from_slice(&c[..c.len().min(room)]);
                    if c.len() >= room {
                        break;
                    }
                }
                Err(e) => {
                    failure = Some(classify(&e));
                    break;
                }
            }
        }
    }
    ledger
        .log(Hop {
            method,
            url: &url,
            started,
            started_ms,
            status: Some(status.as_u16()),
            bytes: Some(body.len() as u64),
            error: failure.as_ref().map(ToString::to_string),
        })
        .await;
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(Probed {
        final_url: url,
        status: status.as_u16(),
        headers,
        body,
    })
}

/// One request to an admin-configured API whose answer the caller reads
/// itself, streamed (AI providers). It never follows a redirect: a
/// 3xx comes back as the answer and the caller refuses it, so a secret
/// header never travels to another host. Only hops on `trusted` may reach
/// private addresses.
pub struct Call<'a> {
    pub accept: &'static str,
    pub headers: &'a [(&'static str, String)],
    /// A `POST` body with its content type; `None` sends a `GET` (or a
    /// `DELETE` with [`Call::delete`]).
    pub body: Option<(&'static str, &'a [u8])>,
    /// Send `DELETE` (without a body).
    pub delete: bool,
    pub trusted: Option<&'a url::Origin>,
    pub check: AddrCheck,
}

/// A request that reached the server (any status); its ledger entry is
/// written by [`Answered::log`] once the caller has read the body.
pub struct Answer {
    pub resp: reqwest::Response,
    pub status: u16,
    pub url: Url,
    method: &'static str,
    started: Instant,
    started_ms: i64,
}

impl Answer {
    /// Takes the response out (its body is then read by the caller); the
    /// ledger details stay in the returned [`Answered`].
    pub fn split(self) -> (reqwest::Response, Answered) {
        (
            self.resp,
            Answered {
                status: self.status,
                url: self.url,
                method: self.method,
                started: self.started,
                started_ms: self.started_ms,
            },
        )
    }
}

/// [`Answer`] without its response (see [`Answer::split`]).
pub struct Answered {
    pub status: u16,
    pub url: Url,
    method: &'static str,
    started: Instant,
    started_ms: i64,
}

impl Answered {
    /// Writes the ledger entry of this request.
    pub async fn log(&self, ledger: &Ledger, bytes: Option<u64>, error: Option<String>) {
        ledger
            .log(Hop {
                method: self.method,
                url: &self.url,
                started: self.started,
                started_ms: self.started_ms,
                status: Some(self.status),
                bytes,
                error,
            })
            .await;
    }
}

/// Logs a request that never got an answer because the caller gave up on
/// it (cancelled while waiting).
pub async fn log_abandoned(
    ledger: &Ledger,
    method: &'static str,
    url: &Url,
    started: Instant,
    started_ms: i64,
) {
    ledger
        .log(Hop {
            method,
            url,
            started,
            started_ms,
            status: None,
            bytes: None,
            error: Some("cancelled".into()),
        })
        .await;
}

/// Sends one [`Call`]: vetted, pinned address, no redirect followed, the
/// policy's total timeout for the whole exchange (body included). Failures
/// before an answer are logged here; an answer is logged by the caller
/// ([`Answered::log`], after [`Answer::split`]).
pub async fn call(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    req: &Call<'_>,
) -> Result<Answer, FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let send = Send {
        accept: req.accept,
        headers: req.headers,
        body: req.body,
        follow: false,
        trusted: req.trusted,
        head: false,
        delete: req.delete,
        any_status: true,
        agent: None,
    };
    let Opened {
        resp,
        url,
        method,
        started,
        started_ms,
    } = open_with(ledger, policy, url, req.check, &send, deadline).await?;
    let status = resp.status().as_u16();
    Ok(Answer {
        resp,
        status,
        url,
        method,
        started,
        started_ms,
    })
}

/// Largest web page a snapshot reads (bytes).
pub const MAX_PAGE_BYTES: u64 = 5 * 1024 * 1024;

/// A web page read into memory (snapshot of a link document).
pub struct FetchedPage {
    pub body: Vec<u8>,
    /// The `Content-Type` header (charset included).
    pub content_type: String,
    /// The URL the page came from (after redirects, without fragment).
    pub final_url: Url,
}

/// Reads one web page (HTML only) with the same rules as [`fetch`]: vetted
/// and logged hops, redirects, timeouts. Nothing the page refers to
/// (images, scripts, styles, frames) is requested. At most
/// `min(policy.max_bytes, MAX_PAGE_BYTES)` bytes.
pub async fn fetch_page(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
) -> Result<FetchedPage, FetchError> {
    fetch_page_checked(ledger, policy, url, check_ip).await
}

pub(crate) async fn fetch_page_checked(
    ledger: &Ledger,
    policy: &Policy,
    url: Url,
    check: AddrCheck,
) -> Result<FetchedPage, FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let limit = policy.max_bytes.min(MAX_PAGE_BYTES);
    let Opened {
        resp,
        url,
        method,
        started,
        started_ms,
    } = open_checked(
        ledger,
        policy,
        url,
        check,
        "text/html, application/xhtml+xml;q=0.9, */*;q=0.1",
        None,
        deadline,
    )
    .await?;
    let status = resp.status();
    let hop = |bytes: Option<u64>, error: Option<String>| Hop {
        method,
        url: &url,
        started,
        started_ms,
        status: Some(status.as_u16()),
        bytes,
        error,
    };
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let lower = content_type.to_ascii_lowercase();
    if !(lower.starts_with("text/html") || lower.starts_with("application/xhtml+xml")) {
        let err = FetchError::Unsupported(format!(
            "the link does not open a web page (Content-Type: {})",
            if content_type.is_empty() {
                "unknown"
            } else {
                &content_type
            }
        ));
        ledger.log(hop(Some(0), Some(err.to_string()))).await;
        return Err(err);
    }
    let declared: Option<u64> = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    if declared.is_some_and(|n| n > limit) {
        let err = FetchError::TooLarge(limit);
        ledger.log(hop(Some(0), Some(err.to_string()))).await;
        return Err(err);
    }
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let err = classify(&e);
                ledger
                    .log(hop(Some(body.len() as u64), Some(err.to_string())))
                    .await;
                return Err(err);
            }
        };
        if body.len() as u64 + chunk.len() as u64 > limit {
            let err = FetchError::TooLarge(limit);
            ledger
                .log(hop(Some(body.len() as u64), Some(err.to_string())))
                .await;
            return Err(err);
        }
        body.extend_from_slice(&chunk);
    }
    if body.is_empty() {
        let err = FetchError::Unsupported("the page is empty".into());
        ledger.log(hop(Some(0), Some(err.to_string()))).await;
        return Err(err);
    }
    ledger.log(hop(Some(body.len() as u64), None)).await;
    Ok(FetchedPage {
        body,
        content_type,
        final_url: url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn address_policy() {
        for blocked in [
            "127.0.0.1",
            "127.8.9.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.10",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "::127.0.0.1",
        ] {
            assert!(
                check_ip(ip(blocked), false).is_err(),
                "{blocked} must be blocked"
            );
        }
        for always in [
            "0.0.0.0",
            "0.1.2.3",
            "224.0.0.1",
            "239.255.255.250",
            "255.255.255.255",
            "240.0.0.1",
            "192.0.2.1",
            "198.51.100.7",
            "203.0.113.9",
            "198.18.0.1",
            "::",
            "ff02::1",
            "2001:db8::1",
            "::ffff:0.0.0.0",
            "::ffff:224.0.0.1",
        ] {
            assert!(check_ip(ip(always), false).is_err(), "{always}");
            assert!(
                check_ip(ip(always), true).is_err(),
                "{always} even when private allowed"
            );
        }
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "2a00:1450:4001::1",
        ] {
            assert!(check_ip(ip(public), false).is_ok(), "{public}");
        }
        for metadata in [
            "169.254.169.254",
            "100.100.100.200",
            "fd00:ec2::254",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "::169.254.169.254",
            "169.254.170.2",
            "2002:a9fe:a9fe::1",
            "2002:a9fe:aa02::",
            "64:ff9b:1::a9fe:a9fe",
            "64:ff9b:1:abcd::a9fe:aa02",
            // Teredo, client 169.254.169.254 (inverted: 5601:5601).
            "2001:0:4136:e378:8000:63bf:5601:5601",
        ] {
            assert_eq!(
                check_ip(ip(metadata), true),
                Err("a cloud metadata address"),
                "{metadata} is blocked even when private networks are allowed"
            );
        }
        for private in [
            "127.0.0.1",
            "192.168.1.10",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fd00:ec2::253",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:10a::1",
            "64:ff9b:1::a00:1",
            // Teredo, client 192.168.1.10.
            "2001:0:4136:e378:8000:63bf:3f57:fef5",
        ] {
            assert!(
                check_ip(ip(private), true).is_ok(),
                "{private} allowed by the setting"
            );
        }
    }

    #[test]
    fn urls() {
        assert!(
            parse_url(
                "https://media3.bosch-home.com/Documents/x.pdf#page=2",
                false
            )
            .is_ok()
        );
        assert_eq!(
            parse_url("https://a.example/x.pdf#frag", false)
                .unwrap()
                .as_str(),
            "https://a.example/x.pdf"
        );
        for bad in [
            "ftp://example.com/x.pdf",
            "file:///etc/passwd",
            "gopher://x",
            "https://user:pw@example.com/x.pdf",
            "not a url",
        ] {
            assert!(parse_url(bad, true).is_err(), "{bad}");
        }
        // Aggregators: allowed by default, refused when switched off.
        for agg in [
            "https://www.manualslib.com/manual/1.html",
            "https://manuals.plus/bosch/x",
            "https://de.manua.ls/x",
            "https://MANUALZZ.COM./x",
        ] {
            assert!(parse_url(agg, true).is_ok(), "{agg}");
            assert!(parse_url(agg, false).is_err(), "{agg}");
        }
        assert!(!is_aggregator("notmanualslib.com"));
        assert_eq!(
            ledger_url(&Url::parse("https://a.example:8443/p/x.pdf?token=secret#f").unwrap()),
            "https://a.example:8443/p/x.pdf"
        );
    }

    #[test]
    fn filenames() {
        assert_eq!(
            disposition_filename("attachment; filename=\"a b.pdf\"").as_deref(),
            Some("a b.pdf")
        );
        assert_eq!(
            disposition_filename("attachment; filename=x.pdf; filename*=UTF-8''Sp%C3%BCler.pdf")
                .as_deref(),
            Some("Spüler.pdf")
        );
        assert_eq!(disposition_filename("inline"), None);
        assert_eq!(
            url_filename(&Url::parse("https://a.example/d/Bosch%20SMV.pdf?x=1").unwrap())
                .as_deref(),
            Some("Bosch SMV.pdf")
        );
        assert_eq!(
            url_filename(&Url::parse("https://a.example/").unwrap()),
            None
        );
    }

    /// A database for the ledger and a temporary directory.
    fn ledger() -> (tempfile::TempDir, Ledger) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(dir.path()).unwrap();
        let ledger = Ledger {
            db,
            feature: "url_import",
            user_id: None,
        };
        (dir, ledger)
    }

    async fn serve(app: axum::Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn policy(allow_private: bool, total_timeout: Duration) -> Policy {
        Policy {
            allow_private,
            allow_aggregators: true,
            max_bytes: 1024 * 1024,
            total_timeout,
        }
    }

    /// Treats 127.0.0.1 (the test server) as a public address; everything
    /// else gets the real policy.
    fn test_server_is_public(ip: IpAddr, allow_private: bool) -> Result<(), &'static str> {
        if ip == IpAddr::V4(Ipv4Addr::LOCALHOST) {
            Ok(())
        } else {
            check_ip(ip, allow_private)
        }
    }

    #[tokio::test]
    async fn a_redirect_to_a_blocked_address_is_refused_with_the_setting_off() {
        use axum::response::Redirect;
        use axum::routing::get;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let addr = serve(axum::Router::new().route(
            "/{*p}",
            get(|uri: axum::http::Uri| async move {
                HITS.fetch_add(1, Ordering::SeqCst);
                let port = uri.path().trim_start_matches('/').to_owned();
                match uri.path() {
                    "/metadata" => Redirect::temporary("http://169.254.169.254/latest/"),
                    _ => Redirect::temporary(&format!("http://127.0.0.2:{port}/x.pdf")),
                }
            }),
        ))
        .await;
        let (dir, ledger) = ledger();
        let tmp = dir.path().join("tmp");

        // 127.0.0.1 counts as public here; its redirect to another loopback
        // address is refused (the setting is off), with the hint.
        let url = Url::parse(&format!("http://{addr}/{}", addr.port())).unwrap();
        let err = fetch_checked(
            &ledger,
            &policy(false, TOTAL_TIMEOUT),
            url,
            &tmp,
            test_server_is_public,
            None,
            &[],
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, FetchError::Blocked(_)), "{err}");
        let msg = err.to_string();
        assert!(
            msg.contains("127.0.0.2") && msg.contains("loopback"),
            "{msg}"
        );
        assert!(msg.contains("an admin can allow"), "{msg}");
        assert_eq!(HITS.load(Ordering::SeqCst), 1, "the second hop never left");

        // A redirect to the metadata address is refused even with the
        // setting on, and without the (useless) hint.
        let url = Url::parse(&format!("http://{addr}/metadata")).unwrap();
        let err = fetch(&ledger, &policy(true, TOTAL_TIMEOUT), url, &tmp)
            .await
            .err()
            .unwrap();
        let msg = err.to_string();
        assert!(matches!(err, FetchError::Blocked(_)), "{msg}");
        assert!(msg.contains("cloud metadata"), "{msg}");
        assert!(!msg.contains("an admin can allow"), "{msg}");

        // The documentation range is always blocked: no hint either.
        let err = fetch(
            &ledger,
            &policy(false, TOTAL_TIMEOUT),
            parse_url("http://192.0.2.2/x.pdf", true).unwrap(),
            &tmp,
        )
        .await
        .err()
        .unwrap();
        let msg = err.to_string();
        assert!(msg.contains("documentation"), "{msg}");
        assert!(!msg.contains("an admin can allow"), "{msg}");
    }

    #[tokio::test]
    async fn the_total_timeout_covers_slow_headers_and_stalled_bodies() {
        use axum::routing::get;
        let addr = serve(
            axum::Router::new()
                .route(
                    "/slow",
                    get(|| async {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        "late"
                    }),
                )
                .route(
                    "/stall",
                    get(|| async {
                        // Headers and the start of a PDF, then nothing.
                        let first = futures_util::stream::once(async {
                            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"%PDF-1.4\n"))
                        });
                        let body = first.chain(futures_util::stream::pending());
                        axum::response::Response::builder()
                            .header("content-type", "application/pdf")
                            .body(axum::body::Body::from_stream(body))
                            .unwrap()
                    }),
                ),
        )
        .await;
        let (dir, ledger) = ledger();
        let tmp = dir.path().join("tmp");
        for path in ["slow", "stall"] {
            let started = Instant::now();
            let url = Url::parse(&format!("http://{addr}/{path}")).unwrap();
            let err = fetch(
                &ledger,
                &policy(true, Duration::from_millis(400)),
                url,
                &tmp,
            )
            .await
            .err()
            .unwrap();
            assert!(matches!(err, FetchError::Timeout), "{path}: {err}");
            assert!(started.elapsed() < Duration::from_secs(5), "{path}");
        }
        // Both were logged as failed hops; nothing is left in tmp.
        let conn = ledger.db.connect().unwrap();
        let rows = manualhive_db::outbound::list(&conn, 10, None, None).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.error.is_some()));
        assert_eq!(std::fs::read_dir(&tmp).map(|d| d.count()).unwrap_or(0), 0);
    }

    #[test]
    fn home_only_refuses_public_addresses() {
        for ok in ["127.0.0.1", "192.168.1.20", "10.1.2.3", "fd00::5", "::1"] {
            assert!(check_home_only(ip(ok), false).is_ok(), "{ok}");
        }
        for bad in ["8.8.8.8", "2606:4700::1111", "169.254.169.254", "0.0.0.0"] {
            assert!(check_home_only(ip(bad), true).is_err(), "{bad}");
        }
    }

    /// The IPv6 forms of a public IPv4 address and carrier-grade NAT are
    /// public; `check_ip` refusing them for
    /// SSRF must not make them "home".
    #[test]
    fn home_means_an_explicit_allowlist_on_the_canonical_address() {
        let home = [
            "::ffff:192.168.1.5",
            "::ffff:127.0.0.1",
            "192.168.1.5",
            "10.0.0.2",
            "172.16.0.1",
            "172.31.255.254",
            "169.254.1.1",
            "fd00::1",
            "fc00::1",
            "fe80::1",
            "::1",
            "127.0.0.1",
        ];
        let public = [
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "64:ff9b::c0a8:105",
            "64:ff9b:1::808:808",
            "2002:808:808::1",
            "2002:c0a8:105::1",
            "::8.8.8.8",
            // Teredo: server 65.54.227.120, client 8.8.8.8 (inverted).
            "2001:0:4136:e378:8000:63bf:f7f7:f7f7",
            "100.64.1.1",
            "100.127.255.254",
            "172.32.0.1",
            "8.8.8.8",
            "2606:4700::1111",
        ];
        for h in home {
            assert!(is_home_ip(ip(h)), "{h} is home");
            assert!(check_home_only(ip(h), false).is_ok(), "{h}");
        }
        for p in public {
            assert!(!is_home_ip(ip(p)), "{p} is public");
            assert!(check_home_only(ip(p), false).is_err(), "{p} refused");
            assert!(check_home_only(ip(p), true).is_err(), "{p} refused");
        }
        // Metadata stays refused although link-local is home.
        for m in ["169.254.169.254", "::ffff:169.254.169.254", "fd00:ec2::254"] {
            assert!(check_home_only(ip(m), false).is_err(), "{m}");
        }
        // The SSRF policy for cloud providers is unchanged: these forms are
        // still refused when private networks are not allowed.
        for p in [
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::1",
            "::8.8.8.8",
            "100.64.1.1",
        ] {
            assert!(check_ip(ip(p), false).is_err(), "{p}");
        }
    }
}
