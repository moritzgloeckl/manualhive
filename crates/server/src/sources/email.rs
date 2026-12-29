//! E-mail import over IMAP: polls one mailbox folder, imports PDF and
//! image attachments and PDF links in the body (through the normal URL
//! import with all its address rules) from senders on the allow-list, and
//! marks handled mail (read + `$ManualHive` keyword, or moved to a folder).
//!
//! * The IMAP server is configured by an admin, so a LAN address is fine;
//!   the always-blocked ranges (cloud metadata, ...) are refused, the
//!   name is resolved once and the connection made to the vetted address.
//! * TLS (implicit or STARTTLS) through rustls with the system's roots.
//!   Plain IMAP exists only for the test suite
//!   ([`super::Sources::allow_plain_imap_for_tests`]).
//! * The password is write-only in the API and scrubbed from every error
//!   text before it reaches the ledger, the status or the log.
//! * An empty allow-list disables the import. Mail from other senders is
//!   left untouched (not marked).
//! * The last handled UID per mailbox (with its UIDVALIDITY) is stored, so
//!   a mail is never handled twice, even when the server cannot store the
//!   keyword; storing the same content again finds the existing document.

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_imap::Client;
use futures_util::StreamExt;
use mail_parser::{MessageParser, MimeHeaders};
use manualhive_core::store::{FileKind, clean_filename};
use manualhive_db::documents::{ImportOrigin, Provenance};
use manualhive_db::import_sources::{self, Counts, EMAIL};
use manualhive_db::outbound::{self, EMAIL_IMPORT, NewOutbound};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::rustls;

use crate::AppState;
use crate::api::documents::store_document_from;
use crate::api::{ApiError, db};
use crate::notify::send::{scrub, smtp_addrs};
use crate::store::Upload;

/// Default time between polls.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);
const MIN_INTERVAL_SECS: u64 = 60;
const MAX_INTERVAL_SECS: u64 = 86_400;
/// How long one IMAP step (connect, TLS, a command) may take.
pub const IMAP_TIMEOUT: Duration = Duration::from_secs(30);
/// Most mails looked at per poll (the rest come next time).
const MAX_PER_POLL: usize = 50;
/// Largest mail fetched (it is held in memory while its parts are read).
const MAX_MAIL_BYTES: u32 = 64 * 1024 * 1024;
/// Most links followed per mail.
const MAX_LINKS: usize = 5;
/// Keyword set on handled mail (with \Seen).
pub const KEYWORD: &str = "$ManualHive";

/// What a poll did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PollReport {
    /// `false`: the import is off (or not set up).
    pub ran: bool,
    #[serde(flatten)]
    pub counts: Counts,
    pub error: Option<String>,
    #[serde(skip)]
    pub next_poll: Duration,
}

// --------------------------------------------------------- settings --

/// How the connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tls {
    /// TLS from the first byte (IMAPS, port 993).
    Implicit,
    /// Plain connection upgraded with STARTTLS (port 143).
    StartTls,
    /// No encryption: tests only.
    None,
}

impl Tls {
    fn parse(s: &str) -> Option<Tls> {
        match s {
            "tls" => Some(Tls::Implicit),
            "starttls" => Some(Tls::StartTls),
            "none" => Some(Tls::None),
            _ => None,
        }
    }
    fn default_port(self) -> u16 {
        match self {
            Tls::Implicit => 993,
            Tls::StartTls | Tls::None => 143,
        }
    }
    fn scheme(self) -> &'static str {
        match self {
            Tls::Implicit => "imaps",
            Tls::StartTls | Tls::None => "imap",
        }
    }
}

/// Validated e-mail import settings.
#[derive(Debug, Clone)]
pub struct EmailConfig {
    pub host: String,
    pub port: u16,
    pub tls: Tls,
    pub username: String,
    pub mailbox: String,
    pub allowed_senders: Vec<String>,
    /// `None`: mark as read + keyword; `Some(folder)`: move there.
    pub move_to: Option<String>,
    pub interval: Duration,
    pub import_links: bool,
}

fn take_str(m: &mut Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match m.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim().to_owned();
            Ok((!s.is_empty()).then_some(s))
        }
        Some(_) => Err(format!("{key} must be text")),
    }
}

fn no_controls(s: &str, what: &str) -> Result<(), String> {
    if s.chars().any(char::is_control) || s.len() > 200 {
        Err(format!("{what} is not valid"))
    } else {
        Ok(())
    }
}

/// One allow-list entry: a full address (`a@example.com`) or a domain
/// (`example.com` / `@example.com`). Returns the normalised form.
fn sender_entry(raw: &str) -> Result<String, String> {
    let e = raw.trim().to_ascii_lowercase();
    let valid_domain = |d: &str| {
        !d.is_empty()
            && d.contains('.')
            && d.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    };
    match e.split_once('@') {
        Some(("", d)) if valid_domain(d) => Ok(format!("@{d}")),
        Some((l, d)) if !l.is_empty() && valid_domain(d) && !l.contains(char::is_whitespace) => {
            Ok(e)
        }
        None if valid_domain(&e) => Ok(format!("@{e}")),
        _ => Err(format!(
            "{raw:?} is not an e-mail address or domain (e.g. me@example.com or example.com)"
        )),
    }
}

/// Whether `from` matches the allow-list.
pub fn sender_allowed(allowed: &[String], from: &str) -> bool {
    let from = from.trim().to_ascii_lowercase();
    let Some((_, domain)) = from.rsplit_once('@') else {
        return false;
    };
    allowed.iter().any(|a| match a.strip_prefix('@') {
        Some(d) => d == domain,
        None => *a == from,
    })
}

/// Checks and normalises the settings (unknown keys are refused). `plain`
/// allows `tls: "none"` (tests only).
pub fn validate_config(
    raw: &Map<String, Value>,
    plain: bool,
) -> Result<Map<String, Value>, String> {
    let mut m = raw.clone();
    let mut out = Map::new();
    let host = take_str(&mut m, "host")?.ok_or("the mail server is required")?;
    if host.contains("://") || host.contains('/') || host.contains(char::is_whitespace) {
        return Err("enter the mail server's host name only, e.g. imap.example.com".into());
    }
    no_controls(&host, "the mail server")?;
    let tls_raw = take_str(&mut m, "tls")?.unwrap_or_else(|| "tls".into());
    let tls = match Tls::parse(&tls_raw) {
        Some(Tls::None) if !plain => return Err("tls must be tls or starttls".into()),
        Some(t) => t,
        None => return Err("tls must be tls or starttls".into()),
    };
    let port = match m.remove("port") {
        None | Some(Value::Null) => tls.default_port(),
        Some(v) => v
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .ok_or("port must be a number from 1 to 65535")?,
    };
    let username = take_str(&mut m, "username")?.ok_or("the user name is required")?;
    no_controls(&username, "the user name")?;
    let mailbox = take_str(&mut m, "mailbox")?.unwrap_or_else(|| "INBOX".into());
    no_controls(&mailbox, "the folder")?;
    let senders = match m.remove("allowed_senders") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().ok_or("allowed_senders must be a list of text"))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .map(sender_entry)
            .collect::<Result<Vec<_>, _>>()?,
        Some(Value::String(s)) => s
            .split([',', '\n', ';'])
            .filter(|s| !s.trim().is_empty())
            .map(sender_entry)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("allowed_senders must be a list of text".into()),
    };
    if senders.len() > 100 {
        return Err("at most 100 allowed senders".into());
    }
    let after = take_str(&mut m, "after")?.unwrap_or_else(|| "flag".into());
    let move_to = take_str(&mut m, "move_to")?;
    match after.as_str() {
        "flag" => {}
        "move" => {
            let f = move_to
                .as_deref()
                .ok_or("name the folder to move handled mail to")?;
            no_controls(f, "the folder")?;
            if f == mailbox {
                return Err("move handled mail to a different folder".into());
            }
        }
        _ => return Err("after must be flag or move".into()),
    }
    let interval = match m.remove("interval_secs") {
        None | Some(Value::Null) => DEFAULT_INTERVAL.as_secs(),
        Some(v) => v
            .as_u64()
            .filter(|n| (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(n))
            .ok_or_else(|| {
                format!(
                    "interval_secs must be a number from {MIN_INTERVAL_SECS} to {MAX_INTERVAL_SECS}"
                )
            })?,
    };
    let import_links = match m.remove("import_links") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err("import_links must be true or false".into()),
    };
    if let Some(k) = m.keys().next() {
        return Err(format!("unknown setting {k:?} for e-mail import"));
    }
    out.insert("host".into(), json!(host));
    out.insert("port".into(), json!(port));
    out.insert("tls".into(), json!(tls_raw));
    out.insert("username".into(), json!(username));
    out.insert("mailbox".into(), json!(mailbox));
    out.insert("allowed_senders".into(), json!(senders));
    out.insert("after".into(), json!(after));
    if after == "move" {
        out.insert("move_to".into(), json!(move_to));
    }
    out.insert("interval_secs".into(), json!(interval));
    out.insert("import_links".into(), json!(import_links));
    Ok(out)
}

/// Reads stored (validated) settings; `None` when incomplete.
pub fn parse_config(m: &Map<String, Value>) -> Option<EmailConfig> {
    let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
    let tls = Tls::parse(&s("tls")?)?;
    Some(EmailConfig {
        host: s("host")?,
        port: m
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(tls.default_port()),
        tls,
        username: s("username")?,
        mailbox: s("mailbox").unwrap_or_else(|| "INBOX".into()),
        allowed_senders: m
            .get("allowed_senders")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        move_to: (s("after").as_deref() == Some("move"))
            .then(|| s("move_to"))
            .flatten(),
        interval: m
            .get("interval_secs")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_INTERVAL, Duration::from_secs),
        import_links: m
            .get("import_links")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

/// The server address for the ledger and the status (no user name).
pub fn ledger_url(c: &EmailConfig) -> String {
    format!("{}://{}:{}/{}", c.tls.scheme(), c.host, c.port, c.mailbox)
}

// --------------------------------------------------------- transport --

/// The connection, before or after TLS.
#[derive(Debug)]
enum Conn {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for Conn {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_flush(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// The system's root certificates (loaded once).
fn native_roots() -> Result<rustls::RootCertStore, String> {
    static ROOTS: OnceLock<rustls::RootCertStore> = OnceLock::new();
    let roots = ROOTS.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        let loaded = rustls_native_certs::load_native_certs();
        roots.add_parsable_certificates(loaded.certs);
        roots
    });
    let mut roots = roots.clone();
    for der in crate::test_roots::extra() {
        roots
            .add(rustls::pki_types::CertificateDer::from(der))
            .map_err(|e| format!("TLS setup failed: {e}"))?;
    }
    if roots.is_empty() {
        return Err("no trusted root certificates found on this system".into());
    }
    Ok(roots)
}

/// rustls with the ring provider and the system's root certificates.
pub(crate) fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    // ring is the provider the license policy allows (aws-lc-rs is not);
    // rustls 0.23.48 marks it deprecated only because it lacks
    // post-quantum key exchange.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup failed: {e}"))?
        .with_root_certificates(native_roots()?)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn step<T, E: std::fmt::Display>(
    timeout: Duration,
    what: &str,
    fut: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match tokio::time::timeout(timeout, fut).await {
        Err(_) => Err(format!(
            "no answer to {what} within {} s",
            timeout.as_secs()
        )),
        Ok(Err(e)) => Err(format!("{what} failed: {e}")),
        Ok(Ok(v)) => Ok(v),
    }
}

async fn start_tls(tcp: TcpStream, host: &str, timeout: Duration) -> Result<Conn, String> {
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| format!("{host} is not a valid server name"))?;
    let connector = tokio_rustls::TlsConnector::from(tls_config()?);
    let tls = step(timeout, "the TLS handshake", connector.connect(name, tcp)).await?;
    Ok(Conn::Tls(Box::new(tls)))
}

// ------------------------------------------------------------- mail --

/// PDF links: http(s), path ending in `.pdf`; at most [`MAX_LINKS`].
fn pdf_links(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while out.len() < MAX_LINKS
        && let Some(i) = rest.find("http")
    {
        let cand = &rest[i..];
        if !(cand.starts_with("http://") || cand.starts_with("https://")) {
            rest = &rest[i + 4..];
            continue;
        }
        let end = cand
            .find(|c: char| c.is_whitespace() || "\"'<>()[]{}`".contains(c))
            .unwrap_or(cand.len());
        let url = cand[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let url = url.replace("&amp;", "&");
        let path = url.split(['?', '#']).next().unwrap_or("");
        if path.to_ascii_lowercase().ends_with(".pdf") && !out.contains(&url) {
            out.push(url);
        }
        rest = &cand[end..];
    }
}

/// What one mail holds for us.
struct Parsed {
    /// (file name, bytes)
    files: Vec<(String, Vec<u8>)>,
    links: Vec<String>,
}

fn parse_mail(raw: &[u8]) -> Parsed {
    let mut parsed = Parsed {
        files: Vec::new(),
        links: Vec::new(),
    };
    let Some(msg) = MessageParser::default().parse(raw) else {
        return parsed;
    };
    for part in msg.attachments() {
        let bytes = part.contents();
        let Some(kind) = manualhive_core::store::sniff(bytes) else {
            continue;
        };
        // Images count only as real attachments: inline images are logos
        // and signatures.
        let attached = part
            .content_disposition()
            .is_some_and(|d| d.is_attachment());
        if kind != FileKind::Pdf && !attached {
            continue;
        }
        let name = part
            .attachment_name()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("attachment.{}", ext(kind)));
        parsed.files.push((name, bytes.to_vec()));
    }
    for i in 0..msg.text_body_count() {
        if let Some(t) = msg.body_text(i) {
            pdf_links(&t, &mut parsed.links);
        }
    }
    for i in 0..msg.html_body_count() {
        if let Some(h) = msg.body_html(i) {
            pdf_links(&h, &mut parsed.links);
        }
    }
    parsed
}

fn ext(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Pdf => "pdf",
        FileKind::Jpeg => "jpg",
        FileKind::Png => "png",
        FileKind::Webp => "webp",
        FileKind::Tiff => "tif",
    }
}

/// "E-mail from x, subject y".
fn detail(from: &str, subject: &str) -> String {
    let subject: String = subject
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if subject.trim().is_empty() {
        format!("E-mail from {from}")
    } else {
        format!("E-mail from {from}, subject {}", subject.trim())
    }
}

/// Imports one mail's files and links; adds to `counts`. `Err` only for a
/// storage problem (the poll stops; the mail is tried again).
async fn import_mail(
    state: &AppState,
    cfg: &EmailConfig,
    raw: &[u8],
    from: &str,
    subject: &str,
    counts: &mut Counts,
    notes: &mut Vec<String>,
) -> Result<(), ApiError> {
    let parsed = parse_mail(raw);
    let origin = ImportOrigin {
        source: EMAIL.into(),
        detail: detail(from, subject),
        device_hint: None,
    };
    let mut any = false;
    for (name, bytes) in parsed.files {
        any = true;
        if bytes.len() as u64 > state.config.max_upload_bytes {
            counts.failed += 1;
            notes.push(format!("{name}: larger than the upload limit"));
            continue;
        }
        let mut up = Upload::new(&state.config.tmp_dir())
            .await
            .map_err(ApiError::internal)?;
        up.write(&bytes).await.map_err(ApiError::internal)?;
        let received = up.finish().await.map_err(ApiError::internal)?;
        let Some(kind) = received.kind else {
            counts.failed += 1;
            continue;
        };
        let (doc, created) = store_document_from(
            state,
            received,
            kind,
            clean_filename(&name, "attachment"),
            Provenance::default(),
            Some(origin.clone()),
            "e-mail import",
            crate::api::documents::Placement::background(),
        )
        .await?;
        if created {
            counts.imported += 1;
            tracing::info!(document = doc.id, "e-mail import: attachment imported");
        } else {
            counts.duplicates += 1;
        }
    }
    if cfg.import_links {
        for link in parsed.links {
            any = true;
            let _permit = state
                .import_permits
                .clone()
                .acquire_owned()
                .await
                .map_err(ApiError::internal)?;
            let (fetched, filename) = match crate::api::download_url(state, &link, None).await {
                Ok(f) => f,
                Err(e) if e.status.is_server_error() && e.code == "internal" => return Err(e),
                Err(e) => {
                    counts.failed += 1;
                    notes.push(format!("link not imported: {}", e.message));
                    continue;
                }
            };
            let provenance = Provenance {
                source_url: Some(fetched.final_url.to_string()),
                retrieved_at: Some(manualhive_db::now_ms()),
                official: false,
                link_type: None,
            };
            let (doc, created) = store_document_from(
                state,
                fetched.received,
                fetched.kind,
                filename,
                provenance,
                Some(origin.clone()),
                "e-mail import",
                crate::api::documents::Placement::background(),
            )
            .await?;
            if created {
                counts.imported += 1;
                tracing::info!(document = doc.id, "e-mail import: link imported");
            } else {
                counts.duplicates += 1;
            }
        }
    }
    if !any {
        counts.ignored += 1;
    }
    Ok(())
}

// ------------------------------------------------------------- poll --

#[derive(Debug, Default)]
struct Header {
    uid: u32,
    /// RFC822.SIZE; `None` when the server did not say (treated as too
    /// large, so the cap cannot be skipped).
    size: Option<u32>,
    from: String,
    subject: String,
}

fn parse_header(uid: u32, size: Option<u32>, raw: &[u8]) -> Header {
    let mut h = Header {
        uid,
        size,
        ..Header::default()
    };
    if let Some(msg) = MessageParser::default().parse_headers(raw) {
        h.from = msg
            .from()
            .and_then(|a| a.first())
            .and_then(|a| a.address())
            .unwrap_or("")
            .to_owned();
        h.subject = msg.subject().unwrap_or("").to_owned();
    }
    h
}

/// The stored position in `mailbox`: (uidvalidity, last handled uid).
fn position(state: &Map<String, Value>, mailbox: &str) -> (u64, u32) {
    let m = state.get(mailbox);
    let n = |k: &str| {
        m.and_then(|v| v.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    (n("uidvalidity"), u32::try_from(n("last_uid")).unwrap_or(0))
}

async fn save_position(
    state: &AppState,
    mailbox: &str,
    validity: u64,
    last: u32,
) -> Result<(), ApiError> {
    let mailbox = mailbox.to_owned();
    db(state, move |conn| {
        let mut st = import_sources::state(conn, EMAIL)?;
        st.insert(mailbox, json!({"uidvalidity": validity, "last_uid": last}));
        Ok(import_sources::set_state(conn, EMAIL, &st)?)
    })
    .await
}

/// Why a session ended early.
enum Stop {
    /// Network, TLS, sign-in or IMAP error (shown as the source's error).
    Imap(String),
    /// Storing a document failed.
    Store(ApiError),
}

impl From<String> for Stop {
    fn from(s: String) -> Self {
        Stop::Imap(s)
    }
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        Stop::Store(e)
    }
}

async fn session(
    state: &AppState,
    cfg: &EmailConfig,
    password: &str,
    report: &mut PollReport,
    notes: &mut Vec<String>,
    bytes: &mut u64,
) -> Result<(), Stop> {
    let timeout = state.sources.imap_timeout();
    if cfg.tls == Tls::None && !state.sources.plain_imap_allowed() {
        return Err(Stop::Imap("IMAP without TLS is not allowed".into()));
    }
    let addrs: Vec<SocketAddr> = smtp_addrs(&cfg.host, cfg.port, state.sources.inner.check).await?;
    let mut tcp = None;
    let mut last = String::from("no address to connect to");
    for a in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                tcp = Some(s);
                break;
            }
            Ok(Err(e)) => last = format!("cannot connect to {}:{}: {e}", cfg.host, cfg.port),
            Err(_) => last = format!("cannot connect to {}:{}: timed out", cfg.host, cfg.port),
        }
    }
    let tcp = tcp.ok_or(last)?;
    let conn = match cfg.tls {
        Tls::Implicit => start_tls(tcp, &cfg.host, timeout).await?,
        Tls::StartTls | Tls::None => Conn::Plain(tcp),
    };
    let mut client = Client::new(conn);
    let greeting = step(timeout, "the greeting", client.read_response()).await?;
    if greeting.is_none() {
        return Err(Stop::Imap("the server closed the connection".into()));
    }
    if cfg.tls == Tls::StartTls {
        step(
            timeout,
            "STARTTLS",
            client.run_command_and_check_ok("STARTTLS", None),
        )
        .await?;
        let Conn::Plain(tcp) = client.into_inner() else {
            return Err(Stop::Imap("unexpected TLS state".into()));
        };
        client = Client::new(start_tls(tcp, &cfg.host, timeout).await?);
    }
    let mut s = match tokio::time::timeout(timeout, client.login(&cfg.username, password)).await {
        Err(_) => return Err(Stop::Imap("no answer to the sign-in".into())),
        Ok(Err((e, _))) => return Err(Stop::Imap(format!("sign-in failed: {e}"))),
        Ok(Ok(s)) => s,
    };
    let mbox = step(timeout, "opening the folder", s.select(&cfg.mailbox)).await?;
    let validity = u64::from(mbox.uid_validity.unwrap_or(0));
    let stored = db(state, |conn| Ok(import_sources::state(conn, EMAIL)?)).await?;
    let (old_validity, mut last_uid) = position(&stored, &cfg.mailbox);
    if old_validity != validity {
        last_uid = 0;
    }
    let found = step(
        timeout,
        "searching",
        s.uid_search(format!("UID {}:*", last_uid.saturating_add(1))),
    )
    .await?;
    let mut uids: Vec<u32> = found.into_iter().filter(|u| *u > last_uid).collect();
    uids.sort_unstable();
    uids.truncate(MAX_PER_POLL);
    if uids.is_empty() {
        if old_validity != validity {
            save_position(state, &cfg.mailbox, validity, last_uid).await?;
        }
        let _ = tokio::time::timeout(timeout, s.logout()).await;
        return Ok(());
    }
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut headers = Vec::new();
    {
        let mut stream = step(
            timeout,
            "reading mail headers",
            s.uid_fetch(&set, "(UID RFC822.SIZE BODY.PEEK[HEADER])"),
        )
        .await?;
        while let Some(f) = step(timeout, "reading mail headers", async {
            stream.next().await.transpose()
        })
        .await?
        {
            let (Some(uid), raw) = (f.uid, f.header().unwrap_or(b"")) else {
                continue;
            };
            *bytes += raw.len() as u64;
            headers.push(parse_header(uid, f.size, raw));
        }
    }
    headers.sort_by_key(|h| h.uid);
    for h in headers {
        if !sender_allowed(&cfg.allowed_senders, &h.from) {
            // Not ours: left untouched.
            report.counts.ignored += 1;
            save_position(state, &cfg.mailbox, validity, h.uid).await?;
            continue;
        }
        let too_large = || {
            format!(
                "a mail from {} is larger than {} MiB (or its size is unknown)",
                h.from,
                MAX_MAIL_BYTES / 1024 / 1024
            )
        };
        if h.size.is_none_or(|n| n > MAX_MAIL_BYTES) {
            report.counts.failed += 1;
            notes.push(too_large());
        } else {
            let raw = {
                let mut stream = step(
                    timeout,
                    "reading a mail",
                    s.uid_fetch(h.uid.to_string(), "BODY.PEEK[]"),
                )
                .await?;
                let mut raw = None;
                while let Some(f) = step(timeout * 4, "reading a mail", async {
                    stream.next().await.transpose()
                })
                .await?
                {
                    if f.uid == Some(h.uid)
                        && let Some(b) = f.body()
                    {
                        raw = Some(b.to_vec());
                    }
                }
                raw
            };
            match raw {
                // The size the server announced was wrong.
                Some(raw) if raw.len() > MAX_MAIL_BYTES as usize => {
                    *bytes += raw.len() as u64;
                    report.counts.failed += 1;
                    notes.push(too_large());
                }
                Some(raw) => {
                    *bytes += raw.len() as u64;
                    import_mail(
                        state,
                        cfg,
                        &raw,
                        &h.from,
                        &h.subject,
                        &mut report.counts,
                        notes,
                    )
                    .await?;
                }
                None => {
                    report.counts.failed += 1;
                    notes.push(format!("the server did not send mail {}", h.uid));
                }
            }
        }
        // Remember the mail first: if marking or moving it fails, it is
        // still never imported twice.
        save_position(state, &cfg.mailbox, validity, h.uid).await?;
        match mark_handled(&mut s, cfg, h.uid, timeout).await {
            Ok(()) => {}
            // Refused (e.g. no MOVE here): noted, the next mail goes on.
            Err(MarkError::Refused(e)) => notes.push(e),
            // The session may be out of step: stop here; the next poll
            // starts after this mail.
            Err(MarkError::Broken(e)) => return Err(Stop::Imap(e)),
        }
    }
    let _ = tokio::time::timeout(timeout, s.logout()).await;
    Ok(())
}

/// Why marking a mail failed.
#[derive(Debug)]
enum MarkError {
    /// The server answered NO/BAD: the session is still in step.
    Refused(String),
    /// Timeout, I/O or protocol error: the session may be out of step and
    /// must not be used any further.
    Broken(String),
}

/// One IMAP step for marking, telling refusals from broken sessions.
async fn mark_step<T>(
    timeout: Duration,
    what: &str,
    fut: impl std::future::Future<Output = async_imap::error::Result<T>>,
) -> Result<T, MarkError> {
    use async_imap::error::Error;
    match tokio::time::timeout(timeout, fut).await {
        Err(_) => Err(MarkError::Broken(format!(
            "no answer to {what} within {} s",
            timeout.as_secs()
        ))),
        Ok(Err(e @ (Error::No(_) | Error::Bad(_)))) => {
            Err(MarkError::Refused(format!("{what} failed: {e}")))
        }
        Ok(Err(e)) => Err(MarkError::Broken(format!("{what} failed: {e}"))),
        Ok(Ok(v)) => Ok(v),
    }
}

/// Marks a handled mail: read + keyword (just read when the server does
/// not take keywords), and moves it when configured.
async fn mark_handled(
    s: &mut async_imap::Session<Conn>,
    cfg: &EmailConfig,
    uid: u32,
    timeout: Duration,
) -> Result<(), MarkError> {
    async fn store(
        s: &mut async_imap::Session<Conn>,
        uid: u32,
        flags: &str,
        timeout: Duration,
    ) -> Result<(), MarkError> {
        let mut stream = mark_step(
            timeout,
            "marking the mail",
            s.uid_store(uid.to_string(), flags),
        )
        .await?;
        while mark_step(timeout, "marking the mail", async {
            stream.next().await.transpose()
        })
        .await?
        .is_some()
        {}
        Ok(())
    }
    match store(s, uid, &format!("+FLAGS (\\Seen {KEYWORD})"), timeout).await {
        Ok(()) => {}
        Err(MarkError::Refused(_)) => store(s, uid, "+FLAGS (\\Seen)", timeout).await?,
        Err(broken) => return Err(broken),
    }
    if let Some(folder) = &cfg.move_to {
        mark_step(
            timeout,
            "moving the mail",
            s.uid_mv(uid.to_string(), folder),
        )
        .await?;
    }
    Ok(())
}

/// One poll of the mailbox now.
pub async fn poll(state: &AppState) -> Result<PollReport, ApiError> {
    let _one = state.sources.inner.email.lock().await;
    let (row, secret, switched_on) = db(state, |conn| {
        Ok((
            import_sources::get(conn, EMAIL)?,
            import_sources::secret(conn, EMAIL)?,
            outbound::feature_enabled(conn, EMAIL_IMPORT)?,
        ))
    })
    .await?;
    let cfg = parse_config(&row.config);
    let mut report = PollReport {
        next_poll: cfg.as_ref().map_or(DEFAULT_INTERVAL, |c| c.interval),
        ..PollReport::default()
    };
    if !row.enabled {
        return Ok(report);
    }
    let now = manualhive_db::now_ms();
    let problem = match (&cfg, &secret) {
        _ if !switched_on => {
            Some("E-mail import is switched off under Settings › Internet access".to_owned())
        }
        (None, _) => Some("Finish the e-mail settings first".to_owned()),
        (Some(c), _) if c.allowed_senders.is_empty() => {
            Some("Add at least one allowed sender; until then no mail is imported".to_owned())
        }
        (_, None) => Some("Enter the mail account's password".to_owned()),
        _ => None,
    };
    if let Some(msg) = problem {
        report.error = Some(msg.clone());
        db(state, move |conn| {
            Ok(import_sources::record_poll(conn, EMAIL, now, Some(&msg))?)
        })
        .await?;
        return Ok(report);
    }
    let (cfg, password) = (cfg.expect("checked"), secret.expect("checked"));
    report.ran = true;
    let started = Instant::now();
    let mut notes = Vec::new();
    let mut bytes = 0u64;
    let result = session(state, &cfg, &password, &mut report, &mut notes, &mut bytes).await;
    let clean = |m: &str| scrub(m, Some(&password), None);
    let (error, store_err) = match result {
        Ok(()) => (None, None),
        Err(Stop::Imap(m)) => (Some(clean(&m)), None),
        Err(Stop::Store(e)) => (Some(clean(&e.message)), Some(e)),
    };
    // Per-mail problems are shown when the session itself worked.
    let shown = error.clone().or_else(|| notes.first().map(|n| clean(n)));
    report.error = shown.clone();
    let entry = NewOutbound {
        feature: EMAIL_IMPORT.into(),
        method: "IMAP".into(),
        host: cfg.host.clone(),
        url: Some(ledger_url(&cfg)),
        status: None,
        error: error.clone(),
        bytes: i64::try_from(bytes).ok(),
        duration_ms: i64::try_from(started.elapsed().as_millis()).ok(),
        user_id: None,
        started_at: now,
    };
    let counts = report.counts;
    let end = manualhive_db::now_ms();
    db(state, move |conn| {
        outbound::record(conn, &entry)?;
        import_sources::add_counts(conn, EMAIL, counts, end)?;
        Ok(import_sources::record_poll(
            conn,
            EMAIL,
            end,
            shown.as_deref(),
        )?)
    })
    .await?;
    if let Some(e) = &error {
        tracing::warn!("e-mail import: {e}");
    }
    if let Some(e) = store_err {
        return Err(e);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_validated() {
        let ok = validate_config(
            json!({"host": "imap.example.com", "username": "me",
                   "allowed_senders": ["Me@Example.com", "scanner.example.org", "@x.example"]})
            .as_object()
            .unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(ok["port"], 993);
        assert_eq!(
            ok["allowed_senders"],
            json!(["me@example.com", "@scanner.example.org", "@x.example"])
        );
        for bad in [
            json!({"host": "imap.example.com", "username": "me", "tls": "none"}),
            json!({"host": "imaps://x", "username": "me"}),
            json!({"host": "x", "username": "me", "allowed_senders": ["not an address"]}),
            json!({"host": "x", "username": "me", "after": "move"}),
            json!({"host": "x", "username": "me", "interval_secs": 5}),
            json!({"host": "x", "username": "me", "password": "pw"}),
            json!({"host": "x"}),
        ] {
            assert!(
                validate_config(bad.as_object().unwrap(), false).is_err(),
                "{bad}"
            );
        }
        assert!(
            validate_config(
                json!({"host": "127.0.0.1", "username": "me", "tls": "none"})
                    .as_object()
                    .unwrap(),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn senders_match_addresses_and_domains() {
        let allowed = vec!["me@example.com".to_owned(), "@scans.example".to_owned()];
        assert!(sender_allowed(&allowed, "ME@example.com"));
        assert!(sender_allowed(&allowed, "printer@scans.example"));
        assert!(!sender_allowed(&allowed, "other@example.com"));
        assert!(!sender_allowed(&allowed, "me@example.com.evil"));
        assert!(!sender_allowed(&allowed, ""));
        assert!(!sender_allowed(&[], "me@example.com"));
    }

    #[test]
    fn a_flood_of_links_stops_at_the_limit() {
        let text: String = (0..300_000).map(|i| format!("http://a/{i}.pdf ")).collect();
        let mut v = Vec::new();
        pdf_links(&text, &mut v);
        assert_eq!(v.len(), MAX_LINKS);
    }

    #[test]
    fn pdf_links_are_found_in_text_and_html() {
        let mut v = Vec::new();
        pdf_links(
            "See https://example.com/a.pdf. And <a href=\"http://x.example/m.PDF?x=1&amp;y=2\">m</a> \
             or https://example.com/page.html and https://example.com/a.pdf again",
            &mut v,
        );
        assert_eq!(
            v,
            [
                "https://example.com/a.pdf",
                "http://x.example/m.PDF?x=1&y=2"
            ]
        );
    }
}
