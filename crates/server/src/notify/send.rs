//! Sending one message over one channel: e-mail (SMTP), ntfy, Gotify,
//! Apprise API, a generic JSON webhook (HMAC-SHA256 signed) or a Home
//! Assistant webhook trigger.
//!
//! Channel hosts are configured by admins, so private (LAN) addresses are
//! allowed — an explicit admin choice, unlike user-triggered URL imports.
//! The always-blocked ranges (cloud metadata, multicast, documentation,
//! ...) still apply ([`crate::fetch::check_ip`] with `allow_private`), the
//! name is resolved once and the connection pinned to the vetted address,
//! no redirect is followed and no proxy is used. Every attempt that reached
//! the network is written to the outbound ledger (feature
//! `notifications`); secrets never appear there (query strings are dropped,
//! the Home Assistant webhook id is masked).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use lettre::message::header::ContentType;
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Certificate, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use manualhive_db::Database;
use manualhive_db::notify::Kind;
use manualhive_db::outbound::{self, NOTIFICATIONS, NewOutbound};
use reqwest::Url;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::fetch::{self, AddrCheck};

/// Time for one send (connect, TLS, request, answer).
pub const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// Header carrying the webhook signature: `sha256=<hex HMAC-SHA256 of the
/// body, keyed with the channel secret>` (the GitHub convention).
pub const SIGNATURE_HEADER: &str = "X-ManualHive-Signature-256";
/// Header naming the event (`reminder.due`, `document.processed`, `test`).
pub const EVENT_HEADER: &str = "X-ManualHive-Event";
/// Header with the delivery id (stable across retries; 0 for tests).
pub const DELIVERY_HEADER: &str = "X-ManualHive-Delivery";

fn user_agent() -> String {
    format!(
        "ManualHive/{} (self-hosted manual archive; notifications)",
        manualhive_core::VERSION
    )
}

/// One message to send.
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// Delivery id (0: a test).
    pub id: i64,
    pub event: String,
    pub title: String,
    pub body: String,
    pub data: Value,
    /// A link into the app (needs the public address setting).
    pub link: Option<String>,
    /// E-mail address / ntfy topic; empty: the channel's own.
    pub destination: String,
    pub created_at: i64,
}

/// A channel ready to send: kind, validated config, secret.
#[derive(Debug, Clone)]
pub struct Target {
    pub kind: Kind,
    pub config: Map<String, Value>,
    pub secret: Option<String>,
}

/// Where and as whom the send is logged, and the address policy.
#[derive(Clone)]
pub struct Context {
    pub db: Database,
    pub user_id: Option<i64>,
    pub check: AddrCheck,
    /// How long one HTTP send (or SMTP step) may take; normally
    /// [`SEND_TIMEOUT`].
    pub timeout: Duration,
}

fn s<'a>(config: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    config
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The `X-ManualHive-Signature-256` value for `body`.
pub fn signature(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), body)))
}

/// The JSON body of webhook and Home Assistant messages.
pub fn envelope(m: &Outgoing) -> Value {
    json!({
        "event": m.event,
        "delivery_id": m.id,
        "created_at": m.created_at,
        "title": m.title,
        "message": m.body,
        "url": m.link,
        "data": m.data,
        "source": "manualhive",
    })
}

/// Why a send failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Short reason (scrubbed of secrets once it leaves [`send_detailed`]).
    pub message: String,
    /// No answer at all: the name did not resolve, the connection failed
    /// or timed out. The scheduler then leaves the channel alone for a
    /// while instead of paying another timeout for each new message.
    pub unreachable: bool,
}

impl Failure {
    fn unreachable(message: String) -> Self {
        Failure {
            message,
            unreachable: true,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message,
            unreachable: false,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

/// Sends `m` over `t`. `Err` carries a short reason for the ledger, the
/// delivery row and the "Send test" answer.
pub async fn send(ctx: &Context, t: &Target, m: &Outgoing) -> Result<(), String> {
    send_detailed(ctx, t, m).await.map_err(|f| f.message)
}

/// [`send`], telling whether the server could not be reached at all.
pub async fn send_detailed(ctx: &Context, t: &Target, m: &Outgoing) -> Result<(), Failure> {
    send_inner(ctx, t, m).await.map_err(|f| Failure {
        message: scrub(&f.message, t.secret.as_deref(), None),
        unreachable: f.unreachable,
    })
}

/// Removes secrets from an error text: the channel secret (an app token, a
/// password, a Home Assistant webhook id) and, when given, the full address
/// and its query string (tokens often travel there). Error texts end up in
/// the ledger, the delivery list, the test answer and the log.
pub(crate) fn scrub(msg: &str, secret: Option<&str>, url: Option<&Url>) -> String {
    let mut out = msg.to_owned();
    if let Some(u) = url {
        let full = u.as_str();
        if !full.is_empty() {
            out = out.replace(full, &fetch::ledger_url(u));
        }
        if let Some(q) = u.query().filter(|q| !q.is_empty()) {
            out = out.replace(q, "…");
        }
    }
    if let Some(sec) = secret.filter(|s| !s.is_empty()) {
        out = out.replace(sec, "…");
    }
    out
}

async fn send_inner(ctx: &Context, t: &Target, m: &Outgoing) -> Result<(), Failure> {
    let secret = t.secret.as_deref();
    match t.kind {
        Kind::Email => email(ctx, t, m).await,
        Kind::Ntfy => {
            let base = s(&t.config, "url").ok_or("no server address")?;
            let topic = if m.destination.is_empty() {
                s(&t.config, "topic").ok_or("no topic")?
            } else {
                m.destination.as_str()
            };
            let mut body = json!({
                "topic": topic,
                "title": m.title,
                "message": m.body,
                "tags": ["bell"],
            });
            if let Some(link) = &m.link {
                body["click"] = json!(link);
            }
            let mut headers = vec![];
            if let Some(token) = &t.secret {
                headers.push(("Authorization", format!("Bearer {token}")));
            }
            let url = parse(base)?;
            post(ctx, &url, &fetch::ledger_url(&url), secret, headers, &body).await
        }
        Kind::Gotify => {
            let base = s(&t.config, "url").ok_or("no server address")?;
            let token = t.secret.as_deref().ok_or("no app token")?;
            let url = join(&parse(base)?, "message")?;
            let mut body = json!({"title": m.title, "message": m.body, "priority": 5});
            if let Some(link) = &m.link {
                body["extras"] = json!({"client::notification": {"click": {"url": link}}});
            }
            let headers = vec![("X-Gotify-Key", token.to_owned())];
            post(ctx, &url, &fetch::ledger_url(&url), secret, headers, &body).await
        }
        Kind::Apprise => {
            let url = parse(s(&t.config, "url").ok_or("no address")?)?;
            let mut body = json!({
                "title": m.title,
                "body": match &m.link {
                    Some(l) => format!("{}\n{l}", m.body),
                    None => m.body.clone(),
                },
                "type": "info",
            });
            if let Some(tag) = s(&t.config, "tag") {
                body["tag"] = json!(tag);
            }
            post(ctx, &url, &fetch::ledger_url(&url), secret, vec![], &body).await
        }
        Kind::Webhook => {
            let url = parse(s(&t.config, "url").ok_or("no address")?)?;
            let key = t.secret.as_deref().ok_or("no signing secret")?;
            let body = envelope(m);
            let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
            let headers = vec![
                (SIGNATURE_HEADER, signature(key, &bytes)),
                (EVENT_HEADER, m.event.clone()),
                (DELIVERY_HEADER, m.id.to_string()),
            ];
            post_bytes(ctx, &url, &fetch::ledger_url(&url), secret, headers, bytes).await
        }
        Kind::HomeAssistant => {
            let base = parse(s(&t.config, "url").ok_or("no address")?)?;
            let id = t.secret.as_deref().ok_or("no webhook id")?;
            let url = join(&base, &format!("api/webhook/{id}"))?;
            // The webhook id is the secret: never in the ledger.
            let logged = format!("{}api/webhook/…", fetch::ledger_url(&with_slash(&base)));
            let headers = vec![(EVENT_HEADER, m.event.clone())];
            post(ctx, &url, &logged, secret, headers, &envelope(m)).await
        }
    }
}

fn parse(raw: &str) -> Result<Url, String> {
    Url::parse(raw).map_err(|e| format!("invalid address: {e}"))
}

fn with_slash(base: &Url) -> Url {
    let mut b = base.clone();
    if !b.path().ends_with('/') {
        let p = format!("{}/", b.path());
        b.set_path(&p);
    }
    b
}

fn join(base: &Url, rest: &str) -> Result<Url, String> {
    with_slash(base)
        .join(rest)
        .map_err(|e| format!("invalid address: {e}"))
}

async fn post(
    ctx: &Context,
    url: &Url,
    logged: &str,
    secret: Option<&str>,
    headers: Vec<(&'static str, String)>,
    body: &Value,
) -> Result<(), Failure> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    post_bytes(ctx, url, logged, secret, headers, bytes).await
}

async fn record(ctx: &Context, entry: NewOutbound) {
    let db = ctx.db.clone();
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

async fn post_bytes(
    ctx: &Context,
    url: &Url,
    logged: &str,
    secret: Option<&str>,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
) -> Result<(), Failure> {
    let clean = |m: String| scrub(&m, secret, Some(url));
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https addresses are supported".into());
    }
    let started = Instant::now();
    let started_ms = manualhive_db::now_ms();
    let size = body.len();
    let entry = |status: Option<u16>, error: Option<String>| NewOutbound {
        feature: NOTIFICATIONS.into(),
        method: "POST".into(),
        host: url.host_str().unwrap_or("").to_owned(),
        url: Some(logged.to_owned()),
        status: status.map(i64::from),
        error,
        bytes: i64::try_from(size).ok(),
        duration_ms: i64::try_from(started.elapsed().as_millis()).ok(),
        user_id: ctx.user_id,
        started_at: started_ms,
    };
    let addrs = match fetch::vetted_addrs(url, true, ctx.check).await {
        Ok(a) => a,
        Err(e) => {
            let msg = clean(e.to_string());
            if matches!(url.host(), Some(url::Host::Domain(_))) {
                record(ctx, entry(None, Some(msg.clone()))).await;
            }
            return Err(Failure::unreachable(msg));
        }
    };
    let client =
        fetch::pinned_client(url, &addrs, ctx.timeout).map_err(|e| clean(e.to_string()))?;
    let mut req = client
        .post(url.clone())
        .header(reqwest::header::USER_AGENT, user_agent())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    match req.send().await {
        Err(e) => {
            let msg = if e.is_timeout() {
                format!("no answer within {} s", ctx.timeout.as_secs())
            } else {
                // Never the URL: it may carry a webhook id or a token.
                clean(fetch::describe(&e.without_url()))
            };
            record(ctx, entry(None, Some(msg.clone()))).await;
            // No HTTP answer: timed out, refused, reset or TLS failure.
            Err(Failure::unreachable(msg))
        }
        Ok(res) => {
            let status = res.status();
            if status.is_success() {
                record(ctx, entry(Some(status.as_u16()), None)).await;
                Ok(())
            } else {
                let msg = format!("the server answered {status}");
                record(ctx, entry(Some(status.as_u16()), Some(msg.clone()))).await;
                Err(msg.into())
            }
        }
    }
}

/// How an SMTP connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpTls {
    /// Plain connection upgraded with STARTTLS (required).
    StartTls,
    /// TLS from the first byte (SMTPS, usually port 465).
    Tls,
    /// No encryption (a relay in the home network); no sign-in allowed.
    None,
}

impl SmtpTls {
    pub fn parse(s: &str) -> Option<SmtpTls> {
        match s {
            "starttls" => Some(SmtpTls::StartTls),
            "tls" => Some(SmtpTls::Tls),
            "none" => Some(SmtpTls::None),
            _ => None,
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            SmtpTls::StartTls => 587,
            SmtpTls::Tls => 465,
            SmtpTls::None => 25,
        }
    }
}

/// The host's addresses that pass `check` (private ones allowed).
pub(crate) async fn smtp_addrs(
    host: &str,
    port: u16,
    check: AddrCheck,
) -> Result<Vec<SocketAddr>, String> {
    let lookup = tokio::net::lookup_host((host.to_owned(), port));
    let addrs: Vec<SocketAddr> = match tokio::time::timeout(fetch::DNS_TIMEOUT, lookup).await {
        Err(_) => return Err(format!("looking up {host} timed out")),
        Ok(Err(e)) => return Err(format!("cannot resolve {host}: {e}")),
        Ok(Ok(it)) => it.collect(),
    };
    let mut why = None;
    let ok: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|a| match check(a.ip(), true) {
            Ok(()) => true,
            Err(w) => {
                why.get_or_insert((a.ip(), w));
                false
            }
        })
        .collect();
    if ok.is_empty() {
        return Err(match why {
            Some((ip, w)) => format!("{host} resolves to {ip}, {w}; refusing to connect"),
            None => format!("{host} has no addresses"),
        });
    }
    Ok(ok)
}

fn mailbox(raw: &str, what: &str) -> Result<Mailbox, String> {
    raw.parse::<Mailbox>()
        .map_err(|e| format!("invalid {what} address {raw:?}: {e}"))
}

/// Whether `raw` is a usable e-mail address (sender or recipient).
pub fn valid_mailbox(raw: &str) -> bool {
    raw.parse::<Mailbox>().is_ok()
}

/// The e-mail as sent. The subject holds household text (device and task
/// names, which may contain line breaks): lettre encodes it, so it can never
/// start another header (`Bcc:`) or the body.
fn email_message(
    from: Mailbox,
    to: Mailbox,
    subject: &str,
    text: String,
) -> Result<(Message, Vec<u8>), Failure> {
    let message = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(text)
        .map_err(|e| format!("cannot build the e-mail: {e}"))?;
    let bytes = message.formatted();
    Ok((message, bytes))
}

async fn email(ctx: &Context, t: &Target, m: &Outgoing) -> Result<(), Failure> {
    let host = s(&t.config, "host").ok_or("no mail server")?;
    let tls =
        SmtpTls::parse(s(&t.config, "tls").unwrap_or("starttls")).ok_or("invalid TLS mode")?;
    let port = t
        .config
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(tls.default_port());
    let from = mailbox(s(&t.config, "from").ok_or("no sender address")?, "sender")?;
    if m.destination.is_empty() {
        return Err("no recipient address".into());
    }
    let to = mailbox(&m.destination, "recipient")?;
    let text = match &m.link {
        Some(l) => format!("{}\n\n{l}\n\n-- \nManual Hive", m.body),
        None => format!("{}\n\n-- \nManual Hive", m.body),
    };
    let (message, bytes) = email_message(from, to, &m.title, text)?;

    let started = Instant::now();
    let started_ms = manualhive_db::now_ms();
    let size = bytes.len();
    let entry = |error: Option<String>| NewOutbound {
        feature: NOTIFICATIONS.into(),
        method: "SMTP".into(),
        host: host.to_owned(),
        url: Some(format!("smtp://{host}:{port}")),
        status: None,
        error,
        bytes: i64::try_from(size).ok(),
        duration_ms: i64::try_from(started.elapsed().as_millis()).ok(),
        user_id: ctx.user_id,
        started_at: started_ms,
    };
    let result = tokio::time::timeout(
        ctx.timeout * 2,
        smtp_send(ctx, t, host, port, tls, &message, &bytes),
    )
    .await
    .unwrap_or_else(|_| {
        Err(Failure::unreachable(format!(
            "the mail server did not finish within {} s",
            (ctx.timeout * 2).as_secs()
        )))
    })
    .map_err(|f| Failure {
        message: scrub(&f.message, t.secret.as_deref(), None),
        unreachable: f.unreachable,
    });
    record(ctx, entry(result.as_ref().err().map(|f| f.message.clone()))).await;
    result
}

async fn smtp_send(
    ctx: &Context,
    t: &Target,
    host: &str,
    port: u16,
    tls: SmtpTls,
    message: &Message,
    bytes: &[u8],
) -> Result<(), Failure> {
    let username = s(&t.config, "username");
    if username.is_some() && tls == SmtpTls::None {
        return Err("signing in to the mail server needs STARTTLS or TLS".into());
    }
    let addrs = smtp_addrs(host, port, ctx.check)
        .await
        .map_err(Failure::unreachable)?;
    let hello = ClientId::Domain("localhost".into());
    let params = || {
        let mut b = TlsParameters::builder(host.to_owned());
        for der in crate::test_roots::extra() {
            let cert = Certificate::from_der(der).map_err(|e| format!("TLS setup failed: {e}"))?;
            b = b.add_root_certificate(cert);
        }
        b.build_rustls()
            .map_err(|e| format!("TLS setup failed: {e}"))
    };
    let implicit = if tls == SmtpTls::Tls {
        Some(params()?)
    } else {
        None
    };
    let mut last = String::from("no address to connect to");
    let mut conn = None;
    for addr in addrs {
        match AsyncSmtpConnection::connect_tokio1(
            addr,
            Some(ctx.timeout),
            &hello,
            implicit.clone(),
            None,
        )
        .await
        {
            Ok(c) => {
                conn = Some(c);
                break;
            }
            Err(e) => last = format!("cannot connect to {host}:{port}: {e}"),
        }
    }
    let mut conn = conn.ok_or_else(|| Failure::unreachable(last))?;
    if tls == SmtpTls::StartTls {
        if !conn.can_starttls() {
            conn.abort().await;
            return Err("the mail server does not offer STARTTLS".into());
        }
        conn.starttls(params()?, &hello)
            .await
            .map_err(|e| format!("STARTTLS failed: {e}"))?;
    }
    if let Some(user) = username {
        let creds = Credentials::new(user.to_owned(), t.secret.clone().unwrap_or_default());
        if let Err(e) = conn
            .auth(&[Mechanism::Plain, Mechanism::Login], &creds)
            .await
        {
            conn.abort().await;
            return Err(format!("sign-in failed: {e}").into());
        }
    }
    if let Err(e) = conn.send(message.envelope(), bytes).await {
        conn.abort().await;
        return Err(format!("the mail server refused the message: {e}").into());
    }
    let _ = conn.quit().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Household text in the subject cannot inject headers.
    #[test]
    fn subjects_cannot_inject_headers() {
        let from: Mailbox = "hive@example.com".parse().unwrap();
        let to: Mailbox = "me@example.com".parse().unwrap();
        for subject in [
            "Washer\r\nBcc: evil@example.com",
            "Washer\nBcc: evil@example.com",
            "Washer\r\n\r\nInjected body",
        ] {
            let (_, bytes) =
                email_message(from.clone(), to.clone(), subject, "Hello".into()).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            assert!(
                !head
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("bcc:")),
                "{head}"
            );
            assert!(!body.contains("Injected"), "{body}");
            assert_eq!(body.trim(), "Hello");
        }
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test case 6: a key longer than the block size.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert!(signature("k", b"{}").starts_with("sha256="));
    }

    #[test]
    fn home_assistant_ids_never_reach_the_ledger_url() {
        let base = parse("http://ha.local:8123").unwrap();
        let url = join(&base, "api/webhook/secret-id").unwrap();
        assert_eq!(url.as_str(), "http://ha.local:8123/api/webhook/secret-id");
        let logged = format!("{}api/webhook/…", fetch::ledger_url(&with_slash(&base)));
        assert!(!logged.contains("secret"), "{logged}");
    }

    #[test]
    fn short_secrets_are_scrubbed_too() {
        assert_eq!(
            scrub("login abc refused", Some("abc"), None),
            "login … refused"
        );
        assert_eq!(scrub("pin 7 refused", Some("7"), None), "pin … refused");
        assert_eq!(scrub("nothing", Some(""), None), "nothing");
    }
}
