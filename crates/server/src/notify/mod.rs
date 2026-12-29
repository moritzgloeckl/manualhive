//! The notification scheduler: one Tokio task with a minute tick.
//!
//! Each tick queues what is due (maintenance reminders due today or
//! overdue, warranties ending in 60/14/1 days; document events are queued
//! by database triggers, link-rot findings through
//! [`manualhive_db::notify::Event::link_rot`]) and sends what is pending.
//! The queue lives in SQLite, so a restart neither loses nor repeats a
//! message. Channels are sent to concurrently; within a channel messages go
//! one after the other, each bounded by [`send::SEND_TIMEOUT`]. After the
//! first failure in a channel's batch the rest of that batch is not tried
//! this tick but deferred by a minute (no attempt counted). A channel that
//! could not be reached at all (no answer, connection refused or timed
//! out) is also marked "down" for a minute: messages queued for it in the
//! meantime are deferred without trying, so a hung server costs at most
//! one timeout per minute and later ticks never wait for it. A failed send
//! is retried with backoff ([`manualhive_db::notify::BACKOFF_MS`]).
//!
//! The admin switch `notifications` (Settings → Internet access) stops all
//! sending and queueing of reminders; housekeeping goes on, and messages
//! that wait too long expire ([`manualhive_db::notify::expire_stale`]).

pub mod send;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use manualhive_db::notify::{self, Delivery, Kind};
use manualhive_db::outbound::{self, NOTIFICATIONS};
use manualhive_db::{Database, settings};
use serde_json::{Map, Value};

use crate::fetch::{self, AddrCheck};
use send::{Context, Outgoing, SmtpTls, Target};

/// How often the scheduler wakes up.
pub const TICK: Duration = Duration::from_secs(60);
/// Most deliveries sent per tick.
pub const BATCH: usize = 200;
/// Settings key of the public address (shared with sticker labels).
const PUBLIC_BASE_URL: &str = "public_base_url";

/// What one tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub queued: usize,
    pub sent: usize,
    pub failed: usize,
    /// Not tried because an earlier send on the same channel failed.
    pub deferred: usize,
}

/// The scheduler. Cheap to clone.
#[derive(Clone)]
pub struct Notifier {
    inner: Arc<Inner>,
}

struct Inner {
    db: Database,
    wake: tokio::sync::Notify,
    started: AtomicBool,
    /// One tick at a time (the loop and a test's manual tick).
    running: tokio::sync::Mutex<()>,
    check: AddrCheck,
    timeout: Duration,
    /// Channel id → tick clock (ms) until which the channel counts as
    /// unreachable and is not tried.
    down_until: std::sync::Mutex<HashMap<i64, i64>>,
}

/// What happened to one delivery in a tick.
enum Outcome {
    Sent,
    Failed(String),
    /// Not tried until the given time: an earlier send on the same
    /// channel failed, or the channel is down.
    Deferred(i64),
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier").finish_non_exhaustive()
    }
}

impl Notifier {
    pub fn new(db: Database) -> Self {
        Self::with_timeout(db, send::SEND_TIMEOUT)
    }

    /// A scheduler whose sends time out after `timeout` (tests use a short
    /// one).
    pub fn with_timeout(db: Database, timeout: Duration) -> Self {
        Notifier {
            inner: Arc::new(Inner {
                db,
                wake: tokio::sync::Notify::new(),
                started: AtomicBool::new(false),
                running: tokio::sync::Mutex::new(()),
                check: fetch::check_ip,
                timeout,
                down_until: std::sync::Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Starts the minute tick (once). Needs a Tokio runtime.
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = this.tick().await {
                    tracing::warn!("notification tick failed: {e}");
                }
                tokio::select! {
                    () = tokio::time::sleep(TICK) => {}
                    () = this.inner.wake.notified() => {}
                }
            }
        });
    }

    /// Runs a tick soon (e.g. after an import queued a document event).
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// One tick now, with today's date as SQLite counts it (UTC).
    pub async fn tick(&self) -> Result<TickReport, String> {
        let db = self.inner.db.clone();
        let today = tokio::task::spawn_blocking(move || {
            let conn = db.connect()?;
            notify_today(&conn)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        self.tick_at(manualhive_db::now_ms(), &today).await
    }

    /// One tick at the given clock (tests move it forward).
    pub async fn tick_at(&self, now_ms: i64, today: &str) -> Result<TickReport, String> {
        let _one = self.inner.running.lock().await;
        let db = self.inner.db.clone();
        let today = today.to_owned();
        let work = tokio::task::spawn_blocking(move || -> manualhive_db::Result<_> {
            let conn = db.connect()?;
            // Housekeeping runs even while switched off, so switching back
            // on does not send a stale backlog (triggers keep queueing
            // document events meanwhile).
            notify::expire_stale(&conn, now_ms)?;
            notify::prune(&conn, now_ms)?;
            if !outbound::feature_enabled(&conn, NOTIFICATIONS)? {
                return Ok(None);
            }
            let queued = notify::scan(&conn, &today)?;
            let due = notify::due_deliveries(&conn, now_ms, BATCH)?;
            let base: Option<String> = settings::get(&conn, PUBLIC_BASE_URL)?;
            let mut by_channel: BTreeMap<i64, (Target, Vec<Delivery>)> = BTreeMap::new();
            for d in due {
                let entry = match by_channel.entry(d.channel_id) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(v) => {
                        let c = notify::get(&conn, d.channel_id)?;
                        let secret = notify::secret(&conn, d.channel_id)?;
                        let target = Target {
                            kind: c.kind,
                            config: c.config,
                            secret,
                        };
                        v.insert((target, Vec::new()))
                    }
                };
                entry.1.push(d);
            }
            Ok(Some((queued, base, by_channel)))
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        let Some((queued, base, by_channel)) = work else {
            return Ok(TickReport::default());
        };
        let ctx = Context {
            db: self.inner.db.clone(),
            user_id: None,
            check: self.inner.check,
            timeout: self.inner.timeout,
        };
        // Deferred sends wait a minute: by then the failed one has its own,
        // longer backoff, so a single bad message cannot hold the rest.
        let deferred_until = now_ms + notify::BACKOFF_MS[0];
        let down_until = {
            let mut map = self.inner.down_until.lock().expect("down_until lock");
            map.retain(|_, until| *until > now_ms);
            map.clone()
        };
        let results =
            futures_util::future::join_all(by_channel.into_iter().map(|(id, (target, list))| {
                let ctx = ctx.clone();
                let base = base.clone();
                let down_since = down_until.get(&id).copied();
                let inner = &self.inner;
                async move {
                    if let Some(until) = down_since {
                        // Unreachable a moment ago: don't pay another
                        // timeout (and hold up this tick) for it.
                        return list
                            .into_iter()
                            .map(|d| (d.id, Outcome::Deferred(until)))
                            .collect();
                    }
                    let mut out = Vec::new();
                    let mut failed = false;
                    for d in list {
                        if failed {
                            out.push((d.id, Outcome::Deferred(deferred_until)));
                            continue;
                        }
                        let m = outgoing(&d, base.as_deref());
                        match send::send_detailed(&ctx, &target, &m).await {
                            Ok(()) => out.push((d.id, Outcome::Sent)),
                            Err(f) => {
                                failed = true;
                                if f.unreachable {
                                    inner
                                        .down_until
                                        .lock()
                                        .expect("down_until lock")
                                        .insert(id, deferred_until);
                                }
                                out.push((d.id, Outcome::Failed(f.message)));
                            }
                        }
                    }
                    out
                }
            }))
            .await;
        let results: Vec<(i64, Outcome)> = results.into_iter().flatten().collect();
        let mut report = TickReport {
            queued,
            ..TickReport::default()
        };
        for (_, r) in &results {
            match r {
                Outcome::Sent => report.sent += 1,
                Outcome::Failed(_) => report.failed += 1,
                Outcome::Deferred(_) => report.deferred += 1,
            }
        }
        let db = self.inner.db.clone();
        tokio::task::spawn_blocking(move || -> manualhive_db::Result<()> {
            let conn = db.connect()?;
            for (id, r) in results {
                match r {
                    Outcome::Sent => notify::mark_sent(&conn, id, now_ms)?,
                    Outcome::Failed(e) => {
                        tracing::warn!(delivery = id, "notification not sent: {e}");
                        notify::mark_failed(&conn, id, &e, now_ms)?;
                    }
                    Outcome::Deferred(until) => notify::defer(&conn, id, until)?,
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        Ok(report)
    }
}

/// Today's date (UTC) as SQLite counts it, like the due list and warranties.
fn notify_today(conn: &manualhive_db::rusqlite::Connection) -> manualhive_db::Result<String> {
    manualhive_db::warranty::today(conn)
}

/// A link into the app for a message's subject, when the public address is
/// set: the device, else the document.
pub fn link(base: Option<&str>, data: &Value) -> Option<String> {
    let base = base?.trim_end_matches('/');
    if let Some(id) = data.pointer("/device/id").and_then(Value::as_i64) {
        return Some(format!("{base}/device/{id}"));
    }
    data.pointer("/document/id")
        .and_then(Value::as_i64)
        .map(|id| format!("{base}/view/{id}"))
}

fn outgoing(d: &Delivery, base: Option<&str>) -> Outgoing {
    Outgoing {
        id: d.id,
        event: d.event.clone(),
        title: d.title.clone(),
        body: d.body.clone(),
        link: link(base, &d.payload),
        data: d.payload.clone(),
        destination: d.destination.clone(),
        created_at: d.created_at,
    }
}

// ------------------------------------------------------ validation --

fn http_url(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|e| format!("not a valid address: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("the address must start with http:// or https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("put credentials in the secret field, not in the address".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("the address has no host".into());
    }
    if url.fragment().is_some() {
        return Err("the address must not contain #".into());
    }
    Ok(url.to_string())
}

/// ntfy topic: letters, digits, `-` and `_`, at most 64.
pub fn valid_topic(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 64
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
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

/// Checks and normalises a channel's `config` for its kind (unknown keys
/// are refused). Returns the config to store.
pub fn validate_config(
    kind: Kind,
    config: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut m = config.clone();
    let mut out = Map::new();
    let mut put = |k: &str, v: Value| {
        out.insert(k.to_owned(), v);
    };
    match kind {
        Kind::Email => {
            let host = take_str(&mut m, "host")?.ok_or("the mail server is required")?;
            if host.contains("://") || host.contains('/') || host.contains(char::is_whitespace) {
                return Err("enter the mail server's host name only, e.g. smtp.example.com".into());
            }
            let tls_raw = take_str(&mut m, "tls")?.unwrap_or_else(|| "starttls".into());
            let tls = SmtpTls::parse(&tls_raw).ok_or("tls must be starttls, tls or none")?;
            let port = match m.remove("port") {
                None | Some(Value::Null) => tls.default_port(),
                Some(v) => v
                    .as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p > 0)
                    .ok_or("port must be a number from 1 to 65535")?,
            };
            let from = take_str(&mut m, "from")?.ok_or("the sender address is required")?;
            if !send::valid_mailbox(&from) {
                return Err(format!("{from:?} is not a valid sender address"));
            }
            let username = take_str(&mut m, "username")?;
            if username.is_some() && tls == SmtpTls::None {
                return Err("signing in needs STARTTLS or TLS".into());
            }
            put("host", Value::String(host));
            put("port", Value::from(port));
            put("tls", Value::String(tls_raw));
            put("from", Value::String(from));
            if let Some(u) = username {
                put("username", Value::String(u));
            }
        }
        Kind::Ntfy => {
            let url = take_str(&mut m, "url")?.ok_or("the ntfy server address is required")?;
            put("url", Value::String(http_url(&url)?));
            let topic = take_str(&mut m, "topic")?.ok_or("the topic is required")?;
            if !valid_topic(&topic) {
                return Err("the topic may only contain letters, digits, - and _".into());
            }
            put("topic", Value::String(topic));
        }
        Kind::Gotify | Kind::Webhook | Kind::HomeAssistant => {
            let url = take_str(&mut m, "url")?.ok_or("the address is required")?;
            put("url", Value::String(http_url(&url)?));
        }
        Kind::Apprise => {
            let url = take_str(&mut m, "url")?.ok_or("the Apprise address is required")?;
            put("url", Value::String(http_url(&url)?));
            if let Some(tag) = take_str(&mut m, "tag")? {
                put("tag", Value::String(tag));
            }
        }
    }
    if let Some(k) = m.keys().next() {
        return Err(format!(
            "unknown setting {k:?} for a {} channel",
            kind.as_str()
        ));
    }
    Ok(out)
}

/// Whether a channel of `kind` needs a secret, and what it is called.
pub fn required_secret(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Gotify => Some("the app token"),
        Kind::Webhook => Some("the signing secret"),
        Kind::HomeAssistant => Some("the webhook ID"),
        Kind::Email | Kind::Ntfy | Kind::Apprise => None,
    }
}

/// Checks a secret's form for its kind.
pub fn validate_secret(kind: Kind, secret: &str) -> Result<(), String> {
    match kind {
        Kind::Webhook if secret.len() < 16 => {
            Err("the signing secret needs at least 16 characters".into())
        }
        Kind::HomeAssistant
            if !secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            Err("the webhook ID may only contain letters, digits, - and _".into())
        }
        _ => Ok(()),
    }
}

/// Checks a user's opt-in address for the channel kind; returns what to
/// store.
pub fn validate_address(kind: Kind, address: Option<&str>) -> Result<Option<String>, String> {
    let a = address.map(str::trim).filter(|a| !a.is_empty());
    match kind {
        Kind::Email => {
            let a = a.ok_or("enter the e-mail address to send to")?;
            if a.len() > 320 || !send::valid_mailbox(a) {
                return Err(format!("{a:?} is not a valid e-mail address"));
            }
            Ok(Some(a.to_owned()))
        }
        Kind::Ntfy => match a {
            Some(t) if !valid_topic(t) => {
                Err("the topic may only contain letters, digits, - and _".into())
            }
            other => Ok(other.map(str::to_owned)),
        },
        _ => match a {
            Some(_) => Err("this channel has no personal address".into()),
            None => Ok(None),
        },
    }
}

/// Sends a test message over a channel now (not queued; logged in the
/// ledger as `user_id`).
pub async fn send_test(
    db: Database,
    user_id: i64,
    target: Target,
    destination: String,
    base: Option<String>,
) -> Result<(), String> {
    let data = serde_json::json!({"test": true});
    let m = Outgoing {
        id: 0,
        event: "test".into(),
        title: "Test from Manual Hive".into(),
        body: "This channel works: Manual Hive can reach it.".into(),
        link: base.map(|b| b.trim_end_matches('/').to_owned()),
        data,
        destination,
        created_at: manualhive_db::now_ms(),
    };
    let ctx = Context {
        db,
        user_id: Some(user_id),
        check: fetch::check_ip,
        timeout: send::SEND_TIMEOUT,
    };
    send::send(&ctx, &target, &m).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn configs_are_validated_per_kind() {
        let ok = validate_config(
            Kind::Email,
            &obj(json!({"host": " smtp.example.com ", "from": "Hive <hive@example.com>", "username": "u"})),
        )
        .unwrap();
        assert_eq!(ok["port"], 587);
        assert_eq!(ok["host"], "smtp.example.com");
        for bad in [
            json!({"host": "smtp://x", "from": "a@b.c"}),
            json!({"host": "x", "from": "nope"}),
            json!({"host": "x", "from": "a@b.c", "tls": "none", "username": "u"}),
            json!({"host": "x", "from": "a@b.c", "port": 70000}),
            json!({"host": "x", "from": "a@b.c", "extra": 1}),
        ] {
            assert!(
                validate_config(Kind::Email, &obj(bad.clone())).is_err(),
                "{bad}"
            );
        }
        assert!(
            validate_config(
                Kind::Ntfy,
                &obj(json!({"url": "https://ntfy.sh", "topic": "a b"}))
            )
            .is_err()
        );
        assert!(validate_config(Kind::Webhook, &obj(json!({"url": "ftp://x"}))).is_err());
        assert!(validate_config(Kind::Webhook, &obj(json!({"url": "http://u:p@x/"}))).is_err());
        assert!(
            validate_config(
                Kind::Webhook,
                &obj(json!({"url": "http://192.168.1.5:8080/hook"}))
            )
            .is_ok()
        );
        assert!(validate_secret(Kind::Webhook, "short").is_err());
        assert!(validate_secret(Kind::HomeAssistant, "a/b").is_err());
        assert_eq!(
            validate_address(Kind::Email, Some(" a@b.example "))
                .unwrap()
                .as_deref(),
            Some("a@b.example")
        );
        assert!(validate_address(Kind::Email, None).is_err());
        assert!(validate_address(Kind::Gotify, Some("x")).is_err());
        assert_eq!(validate_address(Kind::Ntfy, Some("")).unwrap(), None);
    }

    #[test]
    fn links_point_at_the_device_or_document() {
        let d = json!({"device": {"id": 4}});
        assert_eq!(
            link(Some("https://h.example/"), &d).as_deref(),
            Some("https://h.example/device/4")
        );
        assert_eq!(link(None, &d), None);
        let doc = json!({"document": {"id": 9}});
        assert_eq!(
            link(Some("https://h.example"), &doc).as_deref(),
            Some("https://h.example/view/9")
        );
    }
}
