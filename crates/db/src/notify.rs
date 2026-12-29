//! Notifications: channels (configured by admins), per-user opt-ins
//! and the delivery outbox the scheduler fills and drains.
//!
//! The outbox doubles as the "last sent" memory: every message has a dedupe
//! key (`reminder:<task>:<due date>:due`, `warranty:<device>:<end>:14`, ...)
//! and a row per channel and destination is only ever inserted once, so a
//! restart between ticks, or the next tick, never sends a message again.
//! Document events (imported/processed/failed) are queued by SQLite
//! triggers (migration 0010) for webhook and Home Assistant channels.
//!
//! Network sending lives in the server; this module never sees a socket.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{DbError, NOW_MS, Result, affected, found, maintenance, warranty};

/// Longest channel name (characters).
pub const MAX_NAME_CHARS: usize = 100;
/// Longest secret (bytes).
pub const MAX_SECRET_LEN: usize = 1024;
/// Most channels.
pub const MAX_CHANNELS: i64 = 50;
/// Send attempts before a delivery is given up.
pub const MAX_ATTEMPTS: i64 = 6;
/// Wait after the 1st, 2nd, ... failed attempt (ms): 1 min, 5 min, 30 min,
/// 2 h, 6 h.
pub const BACKOFF_MS: [i64; 5] = [60_000, 300_000, 1_800_000, 7_200_000, 21_600_000];
/// Sent and failed deliveries are kept this long (ms), then pruned.
pub const KEEP_MS: i64 = 90 * 24 * 3600 * 1000;
/// Warranty reminders: days before the end.
pub const WARRANTY_STAGES: [i64; 3] = [1, 14, 60];

/// What a channel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Email,
    Ntfy,
    Gotify,
    Apprise,
    Webhook,
    HomeAssistant,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Email,
        Kind::Ntfy,
        Kind::Gotify,
        Kind::Apprise,
        Kind::Webhook,
        Kind::HomeAssistant,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::Email => "email",
            Kind::Ntfy => "ntfy",
            Kind::Gotify => "gotify",
            Kind::Apprise => "apprise",
            Kind::Webhook => "webhook",
            Kind::HomeAssistant => "homeassistant",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Personal channels deliver to users who opted in; the others
    /// (machine integrations) deliver every event they carry.
    pub const fn is_personal(self) -> bool {
        matches!(
            self,
            Kind::Email | Kind::Ntfy | Kind::Gotify | Kind::Apprise
        )
    }

    /// The event categories a new channel of this kind carries when the
    /// admin picks none.
    pub fn default_events(self) -> Vec<String> {
        let cats: &[&str] = if self.is_personal() {
            &[REMINDER, WARRANTY, LINK_ROT, RECALL]
        } else {
            CATEGORIES
        };
        cats.iter().map(|c| (*c).to_owned()).collect()
    }
}

/// Event categories (what a channel can carry).
pub const REMINDER: &str = "reminder";
pub const WARRANTY: &str = "warranty";
pub const LINK_ROT: &str = "link_rot";
/// Possible recalls of a device: only editors of the device's
/// space are told on personal channels.
pub const RECALL: &str = "recall";
pub const DOCUMENT_IMPORTED: &str = "document.imported";
pub const DOCUMENT_PROCESSED: &str = "document.processed";
pub const DOCUMENT_FAILED: &str = "document.failed";
pub const CATEGORIES: &[&str] = &[
    REMINDER,
    WARRANTY,
    LINK_ROT,
    RECALL,
    DOCUMENT_IMPORTED,
    DOCUMENT_PROCESSED,
    DOCUMENT_FAILED,
];

/// Whether `category` only exists for machine channels (document events).
pub fn is_document_category(category: &str) -> bool {
    category.starts_with("document.")
}

/// A channel as the API shows it: never the secret, only whether one is set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub enabled: bool,
    pub config: Map<String, Value>,
    pub secret_set: bool,
    pub events: Vec<String>,
    /// Users who opted in (personal channels).
    pub subscribers: i64,
    /// Time (ms) of the last successful delivery.
    pub last_sent_at: Option<i64>,
    /// Error of the newest delivery, when it failed (or is being retried).
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

const CHANNEL_COLS: &str = "c.id, c.name, c.kind, c.enabled, c.config, c.secret IS NOT NULL, \
     c.events, \
     (SELECT count(*) FROM notify_subscriptions s WHERE s.channel_id = c.id), \
     (SELECT max(sent_at) FROM notify_deliveries d WHERE d.channel_id = c.id AND d.status = 'sent'), \
     (SELECT d.last_error FROM notify_deliveries d WHERE d.channel_id = c.id \
        AND d.attempts > 0 ORDER BY coalesce(d.sent_at, d.next_attempt_at) DESC, d.id DESC LIMIT 1), \
     c.created_at, c.updated_at";

fn channel_row(r: &Row<'_>) -> rusqlite::Result<Channel> {
    let kind: String = r.get(2)?;
    let config: String = r.get(4)?;
    let events: String = r.get(6)?;
    Ok(Channel {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: Kind::parse(&kind).unwrap_or(Kind::Webhook),
        enabled: r.get(3)?,
        config: serde_json::from_str(&config).unwrap_or_default(),
        secret_set: r.get(5)?,
        events: serde_json::from_str(&events).unwrap_or_default(),
        subscribers: r.get(7)?,
        last_sent_at: r.get(8)?,
        last_error: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

/// A new channel. The kind-specific `config` is validated by the caller
/// (the server knows URLs and mail addresses); this checks the rest.
#[derive(Debug, Clone, PartialEq)]
pub struct NewChannel {
    pub name: String,
    pub kind: Kind,
    pub enabled: bool,
    pub config: Map<String, Value>,
    pub secret: Option<String>,
    /// `None`: [`Kind::default_events`].
    pub events: Option<Vec<String>>,
}

/// Changes to a channel; `None` keeps a field. `secret: Some(None)` clears
/// the secret.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelUpdate {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub config: Option<Map<String, Value>>,
    pub secret: Option<Option<String>>,
    pub events: Option<Vec<String>>,
}

fn check_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(DbError::Invalid("the channel needs a name".into()));
    }
    if n.chars().count() > MAX_NAME_CHARS {
        return Err(DbError::Invalid(format!(
            "the name must be at most {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(n.to_owned())
}

fn check_secret(secret: &str) -> Result<String> {
    if secret.is_empty() || secret.len() > MAX_SECRET_LEN {
        return Err(DbError::Invalid(format!(
            "the secret must be 1 to {MAX_SECRET_LEN} bytes"
        )));
    }
    if secret.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "the secret must not contain control characters".into(),
        ));
    }
    Ok(secret.to_owned())
}

fn check_events(kind: Kind, events: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for e in events {
        if !CATEGORIES.contains(&e.as_str()) {
            return Err(DbError::Invalid(format!("unknown event {e:?}")));
        }
        if kind.is_personal() && is_document_category(e) {
            return Err(DbError::Invalid(format!(
                "{e} events go to webhooks and Home Assistant only"
            )));
        }
        if !out.contains(e) {
            out.push(e.clone());
        }
    }
    // Stable order (the API compares lists).
    out.sort_by_key(|e| CATEGORIES.iter().position(|c| c == e));
    Ok(out)
}

pub fn create(conn: &Connection, c: &NewChannel, by: Option<i64>) -> Result<Channel> {
    let count: i64 = conn.query_row("SELECT count(*) FROM notify_channels", [], |r| r.get(0))?;
    if count >= MAX_CHANNELS {
        return Err(DbError::Invalid(format!("at most {MAX_CHANNELS} channels")));
    }
    let name = check_name(&c.name)?;
    let secret = c.secret.as_deref().map(check_secret).transpose()?;
    let events = match &c.events {
        Some(e) => check_events(c.kind, e)?,
        None => c.kind.default_events(),
    };
    conn.execute(
        "INSERT INTO notify_channels (name, kind, enabled, config, secret, events, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            name,
            c.kind.as_str(),
            c.enabled,
            serde_json::to_string(&c.config)?,
            secret,
            serde_json::to_string(&events)?,
            by
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn update(conn: &Connection, id: i64, u: &ChannelUpdate) -> Result<Channel> {
    let current = get(conn, id)?;
    if let Some(name) = &u.name {
        conn.execute(
            "UPDATE notify_channels SET name = ?2 WHERE id = ?1",
            params![id, check_name(name)?],
        )?;
    }
    if let Some(on) = u.enabled {
        conn.execute(
            "UPDATE notify_channels SET enabled = ?2 WHERE id = ?1",
            params![id, on],
        )?;
    }
    if let Some(config) = &u.config {
        conn.execute(
            "UPDATE notify_channels SET config = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(config)?],
        )?;
    }
    if let Some(secret) = &u.secret {
        let s = secret.as_deref().map(check_secret).transpose()?;
        conn.execute(
            "UPDATE notify_channels SET secret = ?2 WHERE id = ?1",
            params![id, s],
        )?;
    }
    if let Some(events) = &u.events {
        let events = check_events(current.kind, events)?;
        conn.execute(
            "UPDATE notify_channels SET events = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&events)?],
        )?;
    }
    conn.execute(
        &format!("UPDATE notify_channels SET updated_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    get(conn, id)
}

pub fn get(conn: &Connection, id: i64) -> Result<Channel> {
    found(
        conn.query_row(
            &format!("SELECT {CHANNEL_COLS} FROM notify_channels c WHERE c.id = ?1"),
            [id],
            channel_row,
        ),
        "channel",
    )
}

pub fn list(conn: &Connection) -> Result<Vec<Channel>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CHANNEL_COLS} FROM notify_channels c ORDER BY c.name COLLATE NOCASE, c.id"
    ))?;
    let rows = stmt.query_map([], channel_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The channel's secret (for sending only; never for the API).
pub fn secret(conn: &Connection, id: i64) -> Result<Option<String>> {
    found(
        conn.query_row(
            "SELECT secret FROM notify_channels WHERE id = ?1",
            [id],
            |r| r.get(0),
        ),
        "channel",
    )
}

/// Deletes a channel with its opt-ins and queued deliveries.
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM notify_channels WHERE id = ?1", [id])?,
        "channel",
    )
}

// ---------------------------------------------------------- opt-ins --

/// A personal channel as one user sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserChannel {
    pub channel_id: i64,
    pub name: String,
    pub kind: Kind,
    pub events: Vec<String>,
    pub subscribed: bool,
    /// The user's e-mail address or own ntfy topic.
    pub address: Option<String>,
}

/// The enabled personal channels with this user's opt-in state.
pub fn user_channels(conn: &Connection, user_id: i64) -> Result<Vec<UserChannel>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.name, c.kind, c.events, s.user_id IS NOT NULL, s.address
           FROM notify_channels c
           LEFT JOIN notify_subscriptions s ON s.channel_id = c.id AND s.user_id = ?1
          WHERE c.enabled = 1 AND c.kind IN ('email', 'ntfy', 'gotify', 'apprise')
          ORDER BY c.name COLLATE NOCASE, c.id",
    )?;
    let rows = stmt.query_map([user_id], |r| {
        let kind: String = r.get(2)?;
        let events: String = r.get(3)?;
        Ok(UserChannel {
            channel_id: r.get(0)?,
            name: r.get(1)?,
            kind: Kind::parse(&kind).unwrap_or(Kind::Email),
            events: serde_json::from_str(&events).unwrap_or_default(),
            subscribed: r.get(4)?,
            address: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One user's channel (enabled, personal) or `NotFound`.
pub fn user_channel(conn: &Connection, user_id: i64, channel_id: i64) -> Result<UserChannel> {
    user_channels(conn, user_id)?
        .into_iter()
        .find(|c| c.channel_id == channel_id)
        .ok_or(DbError::NotFound("channel"))
}

/// Opts a user in (or changes the address). The address is validated by
/// the caller per kind.
pub fn subscribe(
    conn: &Connection,
    user_id: i64,
    channel_id: i64,
    address: Option<&str>,
) -> Result<UserChannel> {
    user_channel(conn, user_id, channel_id)?;
    conn.execute(
        "INSERT INTO notify_subscriptions (user_id, channel_id, address) VALUES (?1, ?2, ?3)
         ON CONFLICT (user_id, channel_id) DO UPDATE SET address = excluded.address",
        params![user_id, channel_id, address],
    )?;
    user_channel(conn, user_id, channel_id)
}

/// Where a subscriber's messages go on a channel (as `enqueue` sets
/// `destination`).
const SUB_DESTINATION: &str = "CASE c.kind WHEN 'email' THEN s.address \
     WHEN 'ntfy' THEN coalesce(s.address, '') ELSE '' END";

/// Opts a user out. Their queued messages on the channel are dropped, except
/// those another subscriber shares (a Gotify or Apprise channel, an ntfy
/// channel's common topic: one message for everyone, tagged with the first
/// subscriber); those are handed over to a remaining subscriber.
pub fn unsubscribe(conn: &Connection, user_id: i64, channel_id: i64) -> Result<()> {
    let other = format!(
        "SELECT s.user_id FROM notify_subscriptions s
           JOIN notify_channels c ON c.id = s.channel_id
          WHERE s.channel_id = ?2 AND s.user_id <> ?1
            AND ({SUB_DESTINATION}) = notify_deliveries.destination
          ORDER BY s.user_id LIMIT 1"
    );
    conn.execute(
        &format!(
            "UPDATE notify_deliveries SET user_id = ({other})
              WHERE channel_id = ?2 AND user_id = ?1 AND status = 'pending'
                AND EXISTS ({other})"
        ),
        params![user_id, channel_id],
    )?;
    conn.execute(
        "DELETE FROM notify_deliveries WHERE channel_id = ?2 AND user_id = ?1 AND status = 'pending'",
        params![user_id, channel_id],
    )?;
    affected(
        conn.execute(
            "DELETE FROM notify_subscriptions WHERE user_id = ?1 AND channel_id = ?2",
            params![user_id, channel_id],
        )?,
        "subscription",
    )
}

// ------------------------------------------------------------ events --

/// Something to notify about.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Specific event name (`reminder.due`, `warranty.ending`, ...).
    pub event: String,
    /// The category channels subscribe to ([`CATEGORIES`]).
    pub category: &'static str,
    /// Same key, same message: queued once per channel and destination.
    pub dedupe_key: String,
    /// On personal channels, only this user gets it (a task's assignee),
    /// unless they have not opted in to the channel: then everyone does.
    pub audience: Option<i64>,
    /// On personal channels, only admins and editors of the space get it
    /// (recall suggestions are for those who can confirm them).
    pub editors_only: bool,
    pub title: String,
    pub body: String,
    /// Machine-readable details (webhook payload `data`).
    pub data: Value,
}

/// What the link-rot watch found about a document's source URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRotFinding {
    /// The official URL is gone (404/410, or now a web page).
    Removed,
    /// The file at the URL changed (ETag, Last-Modified or size).
    NewRevision,
}

impl Event {
    /// The hook for the link-rot watch: one message per document,
    /// finding and `marker` (e.g. the new ETag or the check date).
    pub fn link_rot(
        document_id: i64,
        title: &str,
        url: &str,
        finding: LinkRotFinding,
        marker: &str,
    ) -> Event {
        let (event, headline) = match finding {
            LinkRotFinding::Removed => (
                "link_rot.removed",
                format!("Source removed: {title}. Good thing you have a copy."),
            ),
            LinkRotFinding::NewRevision => (
                "link_rot.new_revision",
                format!("New revision available: {title}"),
            ),
        };
        Event {
            event: event.into(),
            category: LINK_ROT,
            dedupe_key: format!("{event}:{document_id}:{marker}"),
            audience: None,
            editors_only: false,
            title: headline,
            body: url.to_owned(),
            data: json!({
                "document": {"id": document_id, "title": title, "source_url": url},
                "finding": finding,
            }),
        }
    }
}

/// What a recall suggestion notification says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallSuggested<'a> {
    pub match_id: i64,
    pub device_id: i64,
    pub device_name: &'a str,
    pub recall_id: i64,
    pub title: &'a str,
    /// "U.S. CPSC", "European Commission – Safety Gate".
    pub source: &'a str,
    pub url: Option<&'a str>,
    /// strong, likely, possible.
    pub confidence: &'a str,
}

impl Event {
    /// The hook for the recall check: one message per device and
    /// recall, ever. Personal channels reach editors of the device's space
    /// only.
    pub fn recall_suggested(r: &RecallSuggested<'_>) -> Event {
        let mut body = format!(
            "Possible recall ({}) for {}: {}. Source: {}. An editor should check it and \
             confirm or dismiss it on the device page.",
            r.confidence, r.device_name, r.title, r.source
        );
        if let Some(u) = r.url {
            body.push_str(&format!(" Official notice: {u}"));
        }
        Event {
            event: "recall.suggested".into(),
            category: RECALL,
            dedupe_key: format!("recall:{}:{}", r.device_id, r.recall_id),
            audience: None,
            editors_only: true,
            title: format!("Possible recall: {}", r.device_name),
            body,
            data: json!({
                "device": {"id": r.device_id, "name": r.device_name},
                "recall": {
                    "id": r.recall_id,
                    "title": r.title,
                    "source": r.source,
                    "url": r.url,
                },
                "match": {"id": r.match_id, "confidence": r.confidence},
            }),
        }
    }
}

/// Queues `e` on every enabled channel that carries its category: once on
/// each machine channel, once per destination of the opted-in users on
/// personal channels (an e-mail channel needs the user's address). Already
/// queued or sent (same dedupe key) is skipped. Returns the rows added.
pub fn enqueue(conn: &Connection, e: &Event) -> Result<usize> {
    let payload = serde_json::to_string(&e.data)?;
    let space = event_space(conn, e)?;
    let machine = conn.execute(
        "INSERT OR IGNORE INTO notify_deliveries (channel_id, event, dedupe_key, title, body, payload)
         SELECT c.id, ?1, ?2, ?3, ?4, ?5 FROM notify_channels c
          WHERE c.enabled = 1 AND c.kind IN ('webhook', 'homeassistant')
            AND EXISTS (SELECT 1 FROM json_each(c.events) WHERE value = ?6)
          ORDER BY c.id",
        params![e.event, e.dedupe_key, e.title, e.body, payload, e.category],
    )?;
    let personal = conn.execute(
        "INSERT OR IGNORE INTO notify_deliveries
             (channel_id, user_id, destination, event, dedupe_key, title, body, payload)
         SELECT c.id, s.user_id,
                CASE c.kind WHEN 'email' THEN s.address WHEN 'ntfy' THEN coalesce(s.address, '')
                            ELSE '' END,
                ?1, ?2, ?3, ?4, ?5
           FROM notify_channels c
           JOIN notify_subscriptions s ON s.channel_id = c.id
           JOIN users u ON u.id = s.user_id AND u.disabled = 0
          WHERE c.enabled = 1 AND c.kind IN ('email', 'ntfy', 'gotify', 'apprise')
            AND EXISTS (SELECT 1 FROM json_each(c.events) WHERE value = ?6)
            AND NOT (c.kind = 'email' AND s.address IS NULL)
            AND (?7 IS NULL OR s.user_id = ?7 OR NOT EXISTS (
                    SELECT 1 FROM notify_subscriptions s2
                      JOIN users u2 ON u2.id = s2.user_id AND u2.disabled = 0
                     WHERE s2.channel_id = c.id AND s2.user_id = ?7))
            AND (?8 IS NULL OR u.role = 'admin' OR EXISTS (
                    SELECT 1 FROM space_members m WHERE m.user_id = s.user_id AND m.space_id = ?8))
            AND (?9 = 0 OR u.role = 'admin' OR (u.role = 'editor' AND EXISTS (
                    SELECT 1 FROM space_members m WHERE m.user_id = s.user_id
                       AND m.role = 'editor' AND (?8 IS NULL OR m.space_id = ?8))))
          ORDER BY c.id, s.user_id",
        params![
            e.event,
            e.dedupe_key,
            e.title,
            e.body,
            payload,
            e.category,
            e.audience,
            space,
            e.editors_only
        ],
    )?;
    Ok(machine + personal)
}

/// The space an event is about, from the device or document in its
/// data: personal channels only reach users who can read that space.
/// Machine channels (webhook, Home Assistant) are set up by an admin and
/// carry every space's events.
fn event_space(conn: &Connection, e: &Event) -> Result<Option<i64>> {
    let id = |key: &str| {
        e.data
            .get(key)
            .and_then(|v| v.get("id"))
            .and_then(Value::as_i64)
    };
    let row = |sql: &str, id: i64| -> Result<Option<i64>> {
        Ok(conn.query_row(sql, [id], |r| r.get(0)).optional()?)
    };
    if let Some(d) = id("device") {
        return row("SELECT space_id FROM devices WHERE id = ?1", d);
    }
    if let Some(d) = id("document") {
        return row("SELECT space_id FROM documents WHERE id = ?1", d);
    }
    Ok(None)
}

fn due_phrase(days_left: i64) -> String {
    match days_left {
        0 => "due today".into(),
        -1 => "overdue since yesterday".into(),
        d if d < 0 => format!("overdue for {} days", -d),
        _ => "due".into(),
    }
}

/// Reminder events for tasks due today ("reminder.due") or overdue
/// ("reminder.overdue"): one of each per task and due date.
pub fn reminder_events(conn: &Connection, today: &str) -> Result<Vec<Event>> {
    let due = maintenance::due_until(conn, today, today)?;
    Ok(due
        .into_iter()
        .map(|d| {
            let stage = if d.days_left >= 0 { "due" } else { "overdue" };
            let t = &d.task;
            Event {
                event: format!("reminder.{stage}"),
                category: REMINDER,
                dedupe_key: format!("reminder:{}:{}:{stage}", t.id, t.next_due),
                audience: t.assignee_id,
                editors_only: false,
                title: format!("{}: {}", d.device_name, t.title),
                body: format!(
                    "{} – {} ({}).",
                    t.title,
                    due_phrase(d.days_left),
                    t.next_due
                ),
                data: json!({
                    "task": {
                        "id": t.id,
                        "title": t.title,
                        "next_due": t.next_due,
                        "days_left": d.days_left,
                        "every": t.every,
                        "unit": t.unit,
                        "assignee_id": t.assignee_id,
                        "document_id": t.document_id,
                        "page_no": t.page_no,
                    },
                    "device": {"id": t.device_id, "name": d.device_name},
                }),
            }
        })
        .collect())
}

/// Warranty events: one per device, end date and stage (60, 14 and 1 days
/// before the end). Only the current stage is sent: a warranty first seen
/// 10 days before its end gets the 14-day message, not the 60-day one.
pub fn warranty_events(conn: &Connection, today: &str) -> Result<Vec<Event>> {
    let max = WARRANTY_STAGES[WARRANTY_STAGES.len() - 1];
    let ending = warranty::ending_within(conn, today, max)?;
    Ok(ending
        .into_iter()
        .filter_map(|w| {
            let stage = WARRANTY_STAGES
                .iter()
                .copied()
                .find(|s| w.days_left <= *s)?;
            let when = match w.days_left {
                0 => "today".to_owned(),
                1 => "tomorrow".to_owned(),
                d => format!("in {d} days"),
            };
            Some(Event {
                event: "warranty.ending".into(),
                category: WARRANTY,
                dedupe_key: format!("warranty:{}:{}:{stage}", w.device_id, w.warranty_end),
                audience: None,
                editors_only: false,
                title: format!("Warranty ends {when}: {}", w.name),
                body: format!(
                    "The warranty of {} ends on {}. Check it now if something is wrong.",
                    w.name, w.warranty_end
                ),
                data: json!({
                    "device": {
                        "id": w.device_id,
                        "name": w.name,
                        "warranty_end": w.warranty_end,
                        "days_left": w.days_left,
                    },
                    "stage_days": stage,
                }),
            })
        })
        .collect())
}

/// Finds due reminders and ending warranties for `today` and queues them.
/// Returns the deliveries added.
pub fn scan(conn: &Connection, today: &str) -> Result<usize> {
    let mut n = 0;
    for e in reminder_events(conn, today)?
        .iter()
        .chain(warranty_events(conn, today)?.iter())
    {
        n += enqueue(conn, e)?;
    }
    Ok(n)
}

// -------------------------------------------------------- deliveries --

/// Where a delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryStatus {
    Pending,
    Sent,
    Failed,
}

/// One queued, sent or failed message.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Delivery {
    pub id: i64,
    pub channel_id: i64,
    pub channel_name: String,
    pub kind: Kind,
    pub user_id: Option<i64>,
    /// E-mail address or ntfy topic; empty: the channel's own.
    pub destination: String,
    pub event: String,
    pub title: String,
    pub body: String,
    pub payload: Value,
    pub status: DeliveryStatus,
    pub attempts: i64,
    pub next_attempt_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub sent_at: Option<i64>,
}

const DELIVERY_COLS: &str = "d.id, d.channel_id, c.name, c.kind, d.user_id, d.destination, \
     d.event, d.title, d.body, d.payload, d.status, d.attempts, d.next_attempt_at, \
     d.last_error, d.created_at, d.sent_at";

fn delivery_row(r: &Row<'_>) -> rusqlite::Result<Delivery> {
    let kind: String = r.get(3)?;
    let payload: String = r.get(9)?;
    let status: String = r.get(10)?;
    Ok(Delivery {
        id: r.get(0)?,
        channel_id: r.get(1)?,
        channel_name: r.get(2)?,
        kind: Kind::parse(&kind).unwrap_or(Kind::Webhook),
        user_id: r.get(4)?,
        destination: r.get(5)?,
        event: r.get(6)?,
        title: r.get(7)?,
        body: r.get(8)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
        status: match status.as_str() {
            "sent" => DeliveryStatus::Sent,
            "failed" => DeliveryStatus::Failed,
            _ => DeliveryStatus::Pending,
        },
        attempts: r.get(11)?,
        next_attempt_at: r.get(12)?,
        last_error: r.get(13)?,
        created_at: r.get(14)?,
        sent_at: r.get(15)?,
    })
}

/// Pending deliveries of enabled channels whose (next) attempt is due at
/// `now_ms`, oldest first.
pub fn due_deliveries(conn: &Connection, now_ms: i64, limit: usize) -> Result<Vec<Delivery>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DELIVERY_COLS} FROM notify_deliveries d
           JOIN notify_channels c ON c.id = d.channel_id AND c.enabled = 1
          WHERE d.status = 'pending' AND d.next_attempt_at <= ?1
          ORDER BY d.id LIMIT ?2"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![now_ms, limit], delivery_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delivery(conn: &Connection, id: i64) -> Result<Delivery> {
    found(
        conn.query_row(
            &format!(
                "SELECT {DELIVERY_COLS} FROM notify_deliveries d
                   JOIN notify_channels c ON c.id = d.channel_id WHERE d.id = ?1"
            ),
            [id],
            delivery_row,
        ),
        "delivery",
    )
}

/// Newest first; `channel` filters.
pub fn recent(conn: &Connection, limit: usize, channel: Option<i64>) -> Result<Vec<Delivery>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DELIVERY_COLS} FROM notify_deliveries d
           JOIN notify_channels c ON c.id = d.channel_id
          WHERE ?1 IS NULL OR d.channel_id = ?1
          ORDER BY d.id DESC LIMIT ?2"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![channel, limit], delivery_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn mark_sent(conn: &Connection, id: i64, now_ms: i64) -> Result<()> {
    affected(
        conn.execute(
            "UPDATE notify_deliveries
                SET status = 'sent', attempts = attempts + 1, sent_at = ?2, last_error = NULL
              WHERE id = ?1",
            params![id, now_ms],
        )?,
        "delivery",
    )
}

/// Longest error text kept.
const MAX_ERROR: usize = 500;

/// Records a failed attempt: retried after [`BACKOFF_MS`], given up
/// (`failed`) after [`MAX_ATTEMPTS`]. Returns the new status.
pub fn mark_failed(conn: &Connection, id: i64, error: &str, now_ms: i64) -> Result<DeliveryStatus> {
    let attempts: i64 = found(
        conn.query_row(
            "SELECT attempts FROM notify_deliveries WHERE id = ?1",
            [id],
            |r| r.get::<_, i64>(0),
        ),
        "delivery",
    )?;
    let attempts = attempts + 1;
    let error: String = error.chars().take(MAX_ERROR).collect();
    let (status, next) = if attempts >= MAX_ATTEMPTS {
        (DeliveryStatus::Failed, now_ms)
    } else {
        let wait = BACKOFF_MS[usize::try_from(attempts - 1)
            .unwrap_or(0)
            .min(BACKOFF_MS.len() - 1)];
        (DeliveryStatus::Pending, now_ms + wait)
    };
    conn.execute(
        "UPDATE notify_deliveries
            SET attempts = ?2, last_error = ?3, next_attempt_at = ?4,
                status = CASE WHEN ?5 THEN 'failed' ELSE 'pending' END
          WHERE id = ?1",
        params![id, attempts, error, next, status == DeliveryStatus::Failed],
    )?;
    Ok(status)
}

/// Postpones a pending delivery to `until` without counting an attempt
/// (its channel just failed on another message).
pub fn defer(conn: &Connection, id: i64, until: i64) -> Result<()> {
    conn.execute(
        "UPDATE notify_deliveries SET next_attempt_at = max(next_attempt_at, ?2)
          WHERE id = ?1 AND status = 'pending'",
        params![id, until],
    )?;
    Ok(())
}

/// A document event not sent within this long is dropped (`failed`,
/// "expired"): after a long outage or with notifications switched off, a
/// backlog of imports is news to nobody.
pub const DOCUMENT_STALE_MS: i64 = 24 * 3600 * 1000;
/// Any other message not sent within this long is dropped too (a paused
/// channel, notifications switched off for a week).
pub const STALE_MS: i64 = 7 * 24 * 3600 * 1000;

/// Marks pending deliveries that waited too long as failed ("expired"), so
/// resuming after a pause does not send a stale backlog. Returns how many.
pub fn expire_stale(conn: &Connection, now_ms: i64) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE notify_deliveries
            SET status = 'failed', next_attempt_at = ?1,
                last_error = 'expired: not sent in time, dropped'
          WHERE status = 'pending'
            AND ((event LIKE 'document.%' AND created_at < ?1 - ?2) OR created_at < ?1 - ?3)",
        params![now_ms, DOCUMENT_STALE_MS, STALE_MS],
    )?)
}

/// Removes sent and failed deliveries older than [`KEEP_MS`]. (An overdue
/// task's reminder pruned this way is sent once more: a gentle nudge every
/// 90 days.)
pub fn prune(conn: &Connection, now_ms: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM notify_deliveries WHERE status <> 'pending' AND created_at < ?1",
        [now_ms - KEEP_MS],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{self, DeviceInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::Role;

    fn channel(conn: &Connection, kind: Kind, events: Option<Vec<&str>>) -> Channel {
        create(
            conn,
            &NewChannel {
                name: format!("{} channel", kind.as_str()),
                kind,
                enabled: true,
                config: Map::new(),
                secret: Some("s3cret".into()),
                events: events.map(|e| e.into_iter().map(Into::into).collect()),
            },
            None,
        )
        .unwrap()
    }

    fn user(conn: &Connection, name: &str) -> i64 {
        crate::users::create(conn, name, None, "x", Role::Editor)
            .unwrap()
            .id
    }

    #[test]
    fn channels_validate_and_hide_the_secret() {
        let conn = crate::open_in_memory().unwrap();
        let c = channel(&conn, Kind::Webhook, None);
        assert!(c.secret_set);
        assert_eq!(c.events, CATEGORIES);
        let json = serde_json::to_string(&c).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
        assert_eq!(secret(&conn, c.id).unwrap().as_deref(), Some("s3cret"));
        let e = channel(&conn, Kind::Email, None);
        assert_eq!(e.events, ["reminder", "warranty", "link_rot", "recall"]);
        // Document events are for machine channels only; unknown ones fail.
        for bad in [vec!["document.imported"], vec!["nope"]] {
            let r = update(
                &conn,
                e.id,
                &ChannelUpdate {
                    events: Some(bad.into_iter().map(Into::into).collect()),
                    ..Default::default()
                },
            );
            assert!(matches!(r, Err(DbError::Invalid(_))), "{r:?}");
        }
        let c = update(
            &conn,
            c.id,
            &ChannelUpdate {
                secret: Some(None),
                events: Some(vec![
                    "warranty".into(),
                    "reminder".into(),
                    "reminder".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!c.secret_set);
        assert_eq!(c.events, ["reminder", "warranty"]);
        assert!(matches!(
            create(
                &conn,
                &NewChannel {
                    name: "  ".into(),
                    kind: Kind::Ntfy,
                    enabled: true,
                    config: Map::new(),
                    secret: None,
                    events: None
                },
                None
            ),
            Err(DbError::Invalid(_))
        ));
    }

    /// Personal channels reach only people who can see the space of
    /// the device or document (admins see every space); machine channels
    /// (webhook, Home Assistant) carry every space's events.
    #[test]
    fn personal_messages_stay_in_their_space() {
        let conn = crate::open_in_memory().unwrap();
        let hook = channel(&conn, Kind::Webhook, None);
        let mail = channel(&conn, Kind::Email, None);
        let ann = user(&conn, "ann");
        let fay = user(&conn, "fay");
        let boss = crate::users::create(&conn, "boss", None, "x", Role::Admin)
            .unwrap()
            .id;
        let flat = crate::spaces::create(&conn, "Holiday flat").unwrap();
        crate::spaces::set_memberships(
            &conn,
            fay,
            &[crate::spaces::Membership {
                space_id: flat.id,
                role: Role::Editor,
            }],
        )
        .unwrap();
        for (u, a) in [(ann, "ann@x"), (fay, "fay@x"), (boss, "boss@x")] {
            subscribe(&conn, u, mail.id, Some(a)).unwrap();
        }
        let home_dev = devices::create(
            &conn,
            HOME,
            &DeviceInput {
                name: "Dishwasher".into(),
                warranty_end: Some("2026-03-10".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let flat_dev = devices::create(
            &conn,
            flat.id,
            &DeviceInput {
                name: "Flat boiler".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        conn.execute(
            "INSERT INTO maintenance_tasks (device_id, title, every, unit, next_due)
             VALUES (?1, 'Bleed the radiators', 1, 'year', '2026-03-09')",
            [flat_dev],
        )
        .unwrap();
        // The flat's reminder and the home's warranty (1 day left).
        assert_eq!(scan(&conn, "2026-03-09").unwrap(), 6);
        let rows = recent(&conn, 100, None).unwrap();
        let to = |event: &str| -> Vec<String> {
            let mut v: Vec<String> = rows
                .iter()
                .filter(|d| d.event == event && d.channel_id == mail.id)
                .map(|d| d.destination.clone())
                .collect();
            v.sort();
            v
        };
        assert_eq!(to("reminder.due"), ["boss@x", "fay@x"]);
        assert_eq!(to("warranty.ending"), ["ann@x", "boss@x"]);
        assert_eq!(
            rows.iter().filter(|d| d.channel_id == hook.id).count(),
            2,
            "the household's webhook gets both"
        );
        let _ = home_dev;
    }

    #[test]
    fn reminders_and_warranties_are_queued_once_per_stage() {
        let conn = crate::open_in_memory().unwrap();
        let hook = channel(&conn, Kind::Webhook, None);
        let mail = channel(&conn, Kind::Email, None);
        let ntfy = channel(&conn, Kind::Ntfy, Some(vec!["reminder"]));
        let ann = user(&conn, "ann");
        let bob = user(&conn, "bob");
        subscribe(&conn, ann, mail.id, Some("ann@example.com")).unwrap();
        // No address: an e-mail channel skips the user.
        subscribe(&conn, bob, mail.id, None).unwrap();
        // Both on the same ntfy topic: one message.
        subscribe(&conn, ann, ntfy.id, None).unwrap();
        subscribe(&conn, bob, ntfy.id, None).unwrap();

        let dev = devices::create(
            &conn,
            HOME,
            &DeviceInput {
                name: "Dishwasher".into(),
                warranty_end: Some("2026-03-15".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        conn.execute(
            "INSERT INTO maintenance_tasks (device_id, title, every, unit, next_due)
             VALUES (?1, 'Clean the filter', 1, 'month', '2026-03-01')",
            [dev],
        )
        .unwrap();

        // 2026-01-01: the warranty is 73 days out, the task not due.
        assert_eq!(scan(&conn, "2026-01-01").unwrap(), 0);
        // 2026-01-20: 54 days → the 60-day stage (webhook + ann's mail).
        assert_eq!(scan(&conn, "2026-01-20").unwrap(), 2);
        assert_eq!(scan(&conn, "2026-01-21").unwrap(), 0, "same stage again");
        // 2026-03-01: task due today (hook, ann's mail, the ntfy topic once)
        // and the 14-day warranty stage (hook, mail; ntfy carries reminders only).
        assert_eq!(scan(&conn, "2026-03-01").unwrap(), 5);
        // Next day: overdue once.
        assert_eq!(scan(&conn, "2026-03-02").unwrap(), 3);
        assert_eq!(scan(&conn, "2026-03-03").unwrap(), 0);
        let rows = recent(&conn, 100, None).unwrap();
        let events: Vec<&str> = rows.iter().rev().map(|d| d.event.as_str()).collect();
        assert_eq!(
            events,
            [
                "warranty.ending",
                "warranty.ending",
                "reminder.due",
                "reminder.due",
                "reminder.due",
                "warranty.ending",
                "warranty.ending",
                "reminder.overdue",
                "reminder.overdue",
                "reminder.overdue",
            ]
        );
        assert!(rows.iter().any(|d| d.destination == "ann@example.com"));
        assert!(rows.iter().all(|d| d.destination != "bob"));
        let r = rows
            .iter()
            .find(|d| d.event == "reminder.overdue" && d.channel_id == hook.id)
            .unwrap();
        assert_eq!(r.title, "Dishwasher: Clean the filter");
        assert_eq!(r.payload["task"]["days_left"], -1);
        // The link-rot hook queues on channels carrying link_rot.
        let e = Event::link_rot(
            7,
            "Manual",
            "https://x.example/m.pdf",
            LinkRotFinding::Removed,
            "2026-03-03",
        );
        assert_eq!(enqueue(&conn, &e).unwrap(), 2);
        assert_eq!(enqueue(&conn, &e).unwrap(), 0);
    }

    #[test]
    fn an_assigned_task_goes_to_its_assignee_when_they_opted_in() {
        let conn = crate::open_in_memory().unwrap();
        let mail = channel(&conn, Kind::Email, None);
        let ann = user(&conn, "ann");
        let bob = user(&conn, "bob");
        let cy = user(&conn, "cy");
        subscribe(&conn, ann, mail.id, Some("ann@example.com")).unwrap();
        subscribe(&conn, bob, mail.id, Some("bob@example.com")).unwrap();
        let mut e = Event {
            event: "reminder.due".into(),
            category: REMINDER,
            dedupe_key: "k1".into(),
            audience: Some(bob),
            editors_only: false,
            title: "t".into(),
            body: "b".into(),
            data: json!({}),
        };
        assert_eq!(enqueue(&conn, &e).unwrap(), 1);
        assert_eq!(
            recent(&conn, 1, None).unwrap()[0].destination,
            "bob@example.com"
        );
        // Cy is not on the channel: everyone gets it.
        e.dedupe_key = "k2".into();
        e.audience = Some(cy);
        assert_eq!(enqueue(&conn, &e).unwrap(), 2);
        // Unsubscribing drops queued messages.
        unsubscribe(&conn, ann, mail.id).unwrap();
        assert_eq!(recent(&conn, 10, None).unwrap().len(), 2);
    }

    #[test]
    fn recall_suggestions_reach_editors_of_the_space_only() {
        let conn = crate::open_in_memory().unwrap();
        let mail = channel(&conn, Kind::Email, None);
        let hook = channel(&conn, Kind::Webhook, None);
        assert!(mail.events.iter().any(|e| e == RECALL));
        let ed = user(&conn, "ed");
        let admin = crate::users::create(&conn, "admin", None, "x", Role::Admin)
            .unwrap()
            .id;
        let rd = crate::users::create(&conn, "rd", None, "x", Role::Reader)
            .unwrap()
            .id;
        // An editor who only reads this space.
        let ro = user(&conn, "ro");
        conn.execute(
            "UPDATE space_members SET role = 'reader' WHERE user_id = ?1",
            [ro],
        )
        .unwrap();
        for (u, a) in [
            (ed, "ed@example.com"),
            (admin, "admin@example.com"),
            (rd, "rd@example.com"),
            (ro, "ro@example.com"),
        ] {
            subscribe(&conn, u, mail.id, Some(a)).unwrap();
        }
        let dev: i64 = conn
            .query_row(
                "INSERT INTO devices (space_id, name)
                 VALUES ((SELECT id FROM spaces LIMIT 1), 'Heater') RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let e = Event::recall_suggested(&RecallSuggested {
            match_id: 1,
            device_id: dev,
            device_name: "Heater",
            recall_id: 9,
            title: "Acme Recalls Heaters",
            source: "U.S. CPSC",
            url: Some("https://www.cpsc.gov/Recalls/x"),
            confidence: "likely",
        });
        // The webhook, the editor and the admin; not the reader, not the
        // read-only member.
        assert_eq!(enqueue(&conn, &e).unwrap(), 3);
        let mut to: Vec<String> = recent(&conn, 10, Some(mail.id))
            .unwrap()
            .into_iter()
            .map(|d| d.destination)
            .collect();
        to.sort();
        assert_eq!(to, ["admin@example.com", "ed@example.com"]);
        assert_eq!(recent(&conn, 10, Some(hook.id)).unwrap().len(), 1);
        // Once per device and recall.
        assert_eq!(enqueue(&conn, &e).unwrap(), 0);
    }

    #[test]
    fn opting_out_keeps_a_message_shared_with_others() {
        let conn = crate::open_in_memory().unwrap();
        let gotify = channel(&conn, Kind::Gotify, None);
        let ntfy = channel(&conn, Kind::Ntfy, None);
        let ann = user(&conn, "ann");
        let bob = user(&conn, "bob");
        for c in [gotify.id, ntfy.id] {
            subscribe(&conn, ann, c, None).unwrap();
            subscribe(&conn, bob, c, None).unwrap();
        }
        // Bob also has a personal ntfy topic on a second channel.
        let topic = channel(&conn, Kind::Ntfy, None);
        subscribe(&conn, bob, topic.id, Some("bobs-topic")).unwrap();
        let e = Event::link_rot(1, "M", "u", LinkRotFinding::Removed, "m");
        // One shared row each on gotify and ntfy, one for bob's topic.
        assert_eq!(enqueue(&conn, &e).unwrap(), 3);
        let shared = |c: i64| {
            recent(&conn, 10, Some(c))
                .unwrap()
                .into_iter()
                .filter(|d| d.status == DeliveryStatus::Pending)
                .map(|d| d.user_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(shared(gotify.id), [Some(ann)]);
        // Ann (the row's tag) opts out: Bob still gets it, now tagged Bob.
        unsubscribe(&conn, ann, gotify.id).unwrap();
        assert_eq!(shared(gotify.id), [Some(bob)]);
        unsubscribe(&conn, ann, ntfy.id).unwrap();
        assert_eq!(shared(ntfy.id), [Some(bob)]);
        // The last subscriber leaving drops it; so does a personal topic.
        unsubscribe(&conn, bob, gotify.id).unwrap();
        assert!(shared(gotify.id).is_empty());
        unsubscribe(&conn, bob, topic.id).unwrap();
        assert!(shared(topic.id).is_empty());
    }

    #[test]
    fn stale_pending_messages_expire() {
        let conn = crate::open_in_memory().unwrap();
        let hook = channel(&conn, Kind::Webhook, None);
        let now = crate::now_ms();
        let day = 24 * 3600 * 1000;
        for (key, event, age) in [
            ("a", "document.imported", day + 1),
            ("b", "document.processed", day - 60_000),
            ("c", "reminder.due", 2 * day),
            ("d", "reminder.due", 8 * day),
        ] {
            conn.execute(
                "INSERT INTO notify_deliveries
                     (channel_id, event, dedupe_key, title, body, payload, created_at)
                 VALUES (?1, ?2, ?3, 't', 'b', '{}', ?4)",
                params![hook.id, event, key, now - age],
            )
            .unwrap();
        }
        assert_eq!(expire_stale(&conn, now).unwrap(), 2);
        let mut left: Vec<String> = due_deliveries(&conn, now, 10)
            .unwrap()
            .into_iter()
            .map(|d| d.event)
            .collect();
        left.sort();
        assert_eq!(left, ["document.processed", "reminder.due"]);
        let expired: Vec<Delivery> = recent(&conn, 10, None)
            .unwrap()
            .into_iter()
            .filter(|d| d.status == DeliveryStatus::Failed)
            .collect();
        assert_eq!(expired.len(), 2);
        assert!(
            expired[0]
                .last_error
                .as_deref()
                .unwrap()
                .starts_with("expired")
        );
    }

    #[test]
    fn failed_sends_back_off_and_give_up() {
        let conn = crate::open_in_memory().unwrap();
        let hook = channel(&conn, Kind::Webhook, None);
        let e = Event::link_rot(1, "M", "u", LinkRotFinding::NewRevision, "etag");
        enqueue(&conn, &e).unwrap();
        let now = crate::now_ms() + 1000;
        let d = due_deliveries(&conn, now, 10).unwrap();
        assert_eq!(d.len(), 1);
        let id = d[0].id;
        let mut t = now;
        for (i, wait) in BACKOFF_MS.iter().enumerate() {
            assert_eq!(
                mark_failed(&conn, id, "HTTP 500", t).unwrap(),
                DeliveryStatus::Pending
            );
            assert!(
                due_deliveries(&conn, t + wait - 1, 10).unwrap().is_empty(),
                "attempt {i}"
            );
            t += wait;
            assert_eq!(due_deliveries(&conn, t, 10).unwrap().len(), 1);
        }
        assert_eq!(
            mark_failed(&conn, id, "HTTP 500", t).unwrap(),
            DeliveryStatus::Failed
        );
        assert!(
            due_deliveries(&conn, t + 1_000_000_000, 10)
                .unwrap()
                .is_empty()
        );
        let c = get(&conn, hook.id).unwrap();
        assert_eq!(c.last_error.as_deref(), Some("HTTP 500"));
        assert_eq!(delivery(&conn, id).unwrap().attempts, MAX_ATTEMPTS);
        assert_eq!(prune(&conn, t + KEEP_MS + 1_000_000).unwrap(), 1);
    }

    #[test]
    fn document_events_are_queued_by_triggers() {
        let conn = crate::open_in_memory().unwrap();
        let hook = channel(
            &conn,
            Kind::Webhook,
            Some(vec!["document.imported", "document.failed"]),
        );
        let ha = channel(&conn, Kind::HomeAssistant, Some(vec!["document.processed"]));
        let _mail = channel(&conn, Kind::Email, None);
        let (doc, _) = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: HOME,
                sha256: "a".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "m.pdf".into(),
                title: Some("Oven manual".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        use manualhive_core::domain::DocStatus;
        crate::documents::set_status(&conn, doc.id, DocStatus::Processing, None).unwrap();
        crate::documents::set_status(&conn, doc.id, DocStatus::Ready, None).unwrap();
        crate::documents::set_status(&conn, doc.id, DocStatus::Ready, None).unwrap();
        crate::documents::set_status(&conn, doc.id, DocStatus::Failed, Some("broken")).unwrap();
        let rows = recent(&conn, 10, None).unwrap();
        let got: Vec<(i64, &str)> = rows
            .iter()
            .rev()
            .map(|d| (d.channel_id, d.event.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (hook.id, "document.imported"),
                (ha.id, "document.processed"),
                (hook.id, "document.failed"),
            ]
        );
        assert_eq!(rows[0].payload["document"]["title"], "Oven manual");
        assert_eq!(rows[0].payload["document"]["error"], "broken");
    }
}
