//! Maintenance: recurring tasks per device, suggestions for new
//! ones (intervals found in the device's manual pages, tasks and
//! consumables of its category preset), what users decided about each
//! suggestion, and the due/overdue list (Home; the scheduler).
//!
//! Suggestions are computed on request from the pages and the preset and
//! never stored; [`maintenance_decisions`] remembers which were approved or
//! dismissed so they are not offered again.

use manualhive_core::intervals::{
    self, FoundInterval, Interval, Unit, add_interval, days_between, extract_intervals,
};
use manualhive_core::presets::{self, Preset};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::devices::check_date;
use crate::warranty::{LogEntry, LogInput, LogKind, max_chars};
use crate::{DbError, NOW_MS, Result, affected, found, opt_trim};

/// Longest task title (characters).
pub const MAX_TITLE_CHARS: usize = 200;
/// Longest task notes (characters).
pub const MAX_NOTES_CHARS: usize = 2000;
/// Most tasks per device.
pub const MAX_TASKS_PER_DEVICE: i64 = 200;
/// Most page suggestions offered per device at once.
pub const MAX_PAGE_SUGGESTIONS: usize = 50;

/// A recurring maintenance task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Task {
    pub id: i64,
    pub device_id: i64,
    pub title: String,
    pub every: u32,
    pub unit: Unit,
    /// `YYYY-MM-DD`
    pub next_due: String,
    /// `YYYY-MM-DD`
    pub last_done: Option<String>,
    pub assignee_id: Option<i64>,
    /// The assignee's display name (else user name).
    pub assignee_name: Option<String>,
    /// The manual page the task came from.
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    pub notes: Option<String>,
    /// The suggestion it was approved from.
    pub source_key: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Editable fields of a task (create and full update).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    pub title: String,
    pub every: u32,
    pub unit: Unit,
    /// Default on create: today plus one interval.
    #[serde(default)]
    pub next_due: Option<String>,
    #[serde(default)]
    pub assignee_id: Option<i64>,
    #[serde(default)]
    pub document_id: Option<i64>,
    #[serde(default)]
    pub page_no: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
}

const COLS: &str = "t.id, t.device_id, t.title, t.every, t.unit, t.next_due, t.last_done, \
                    t.assignee_id, coalesce(nullif(trim(u.display_name), ''), u.username), \
                    t.document_id, t.page_no, t.notes, t.source_key, t.created_at, t.updated_at";
const FROM: &str = "maintenance_tasks t LEFT JOIN users u ON u.id = t.assignee_id";

fn task_row(r: &Row<'_>) -> rusqlite::Result<Task> {
    let unit: String = r.get(4)?;
    Ok(Task {
        id: r.get(0)?,
        device_id: r.get(1)?,
        title: r.get(2)?,
        every: r.get(3)?,
        unit: Unit::parse(&unit).unwrap_or(Unit::Month),
        next_due: r.get(5)?,
        last_done: r.get(6)?,
        assignee_id: r.get(7)?,
        assignee_name: r.get(8)?,
        document_id: r.get(9)?,
        // A page without its document (the document was deleted) is dropped.
        page_no: if r.get::<_, Option<i64>>(9)?.is_some() {
            r.get(10)?
        } else {
            None
        },
        notes: r.get(11)?,
        source_key: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

/// Today's date (UTC) as SQLite sees it.
pub fn today(conn: &Connection) -> Result<String> {
    crate::warranty::today(conn)
}

fn check_interval(every: u32, unit: Unit) -> Result<Interval> {
    let iv = Interval::new(every, unit);
    if !iv.is_valid() {
        return Err(DbError::Invalid(format!(
            "the interval must be between 1 and {} {}s",
            unit.max_every(),
            unit.as_str()
        )));
    }
    Ok(iv)
}

struct Values {
    title: String,
    interval: Interval,
    next_due: Option<String>,
    assignee_id: Option<i64>,
    document_id: Option<i64>,
    page_no: Option<i64>,
    notes: Option<String>,
}

/// What a task already points at: its document and assignee may stay
/// even when they would no longer be accepted for a new task.
#[derive(Debug, Clone, Copy, Default)]
struct Kept {
    document: Option<i64>,
    assignee: Option<i64>,
}

/// Checks a task's fields. A document has to be one of the device's
/// documents, and the assignee a person who sees the device's space,
/// unless the task already pointed at them (the link or the
/// membership may have been removed since).
fn values(conn: &Connection, device_id: i64, t: &TaskInput, kept: Kept) -> Result<Values> {
    let title = crate::required(&t.title, "title")?;
    max_chars(&title, "title", MAX_TITLE_CHARS)?;
    let interval = check_interval(t.every, t.unit)?;
    let next_due = check_date(t.next_due.as_deref(), "next_due")?;
    if let Some(u) = t.assignee_id {
        let user = crate::users::get(conn, u)?;
        if user.disabled {
            return Err(DbError::Invalid(
                "the assignee's account is disabled".into(),
            ));
        }
        let space = crate::devices::get(conn, device_id)?.space_id;
        if kept.assignee != Some(u) && !crate::spaces::can_see(conn, u, space)? {
            // Not a member of the device's space: as if there were no
            // such person.
            return Err(DbError::NotFound("user"));
        }
    }
    if t.page_no.is_some() && t.document_id.is_none() {
        return Err(DbError::Invalid("page_no needs a document_id".into()));
    }
    if let Some(d) = t.document_id {
        let doc = crate::documents::get(conn, d)?;
        if kept.document != Some(d) {
            let linked: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM device_documents
                                 WHERE device_id = ?1 AND document_id = ?2)",
                [device_id, d],
                |r| r.get(0),
            )?;
            if !linked {
                return Err(DbError::Invalid(
                    "the document is not one of the device's documents".into(),
                ));
            }
        }
        if let Some(p) = t.page_no
            && (p < 1 || doc.page_count.is_some_and(|n| p > n))
        {
            return Err(DbError::Invalid(format!("page {p} is not in the document")));
        }
    }
    let notes = opt_trim(t.notes.as_deref());
    if let Some(n) = &notes {
        max_chars(n, "notes", MAX_NOTES_CHARS)?;
    }
    Ok(Values {
        title,
        interval,
        next_due,
        assignee_id: t.assignee_id,
        document_id: t.document_id,
        page_no: t.page_no,
        notes,
    })
}

/// Creates a task. Without `next_due` it is first due one interval after
/// `today`.
pub fn create(
    conn: &Connection,
    device_id: i64,
    t: &TaskInput,
    today: &str,
    source_key: Option<&str>,
    created_by: Option<i64>,
) -> Result<Task> {
    crate::devices::get(conn, device_id)?;
    let v = values(conn, device_id, t, Kept::default())?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM maintenance_tasks WHERE device_id = ?1",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_TASKS_PER_DEVICE {
        return Err(DbError::Conflict(format!(
            "a device can have at most {MAX_TASKS_PER_DEVICE} maintenance tasks"
        )));
    }
    let next_due = match v.next_due {
        Some(d) => d,
        None => add_interval(today, v.interval)
            .ok_or_else(|| DbError::Invalid("today is not a date".into()))?,
    };
    conn.execute(
        "INSERT INTO maintenance_tasks (device_id, title, every, unit, next_due, assignee_id,
                                        document_id, page_no, notes, source_key, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            device_id,
            v.title,
            v.interval.every,
            v.interval.unit.as_str(),
            next_due,
            v.assignee_id,
            v.document_id,
            v.page_no,
            v.notes,
            source_key,
            created_by
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Replaces a task's fields (`next_due` stays when absent).
pub fn update(conn: &Connection, id: i64, t: &TaskInput) -> Result<Task> {
    let current = get(conn, id)?;
    let v = values(
        conn,
        current.device_id,
        t,
        Kept {
            document: current.document_id,
            assignee: current.assignee_id,
        },
    )?;
    affected(
        conn.execute(
            &format!(
                "UPDATE maintenance_tasks SET title = ?2, every = ?3, unit = ?4, next_due = ?5,
                     assignee_id = ?6, document_id = ?7, page_no = ?8, notes = ?9,
                     updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                v.title,
                v.interval.every,
                v.interval.unit.as_str(),
                v.next_due.unwrap_or(current.next_due),
                v.assignee_id,
                v.document_id,
                v.page_no,
                v.notes
            ],
        )?,
        "task",
    )?;
    get(conn, id)
}

pub fn get(conn: &Connection, id: i64) -> Result<Task> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM {FROM} WHERE t.id = ?1"),
            [id],
            task_row,
        ),
        "task",
    )
}

/// A device's tasks, soonest due first.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Task>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM {FROM} WHERE t.device_id = ?1
          ORDER BY t.next_due, t.title COLLATE NOCASE, t.id"
    ))?;
    let rows = stmt.query_map([device_id], task_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every task (backup tools, tests).
pub fn all(conn: &Connection) -> Result<Vec<Task>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM {FROM} ORDER BY t.id"))?;
    let rows = stmt.query_map([], task_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM maintenance_tasks WHERE id = ?1", [id])?,
        "task",
    )
}

/// What marking a task done changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Done {
    pub task: Task,
    /// The device-log entry recording it.
    pub log: LogEntry,
}

/// Marks a task done on `date` (not after `today`): logs it in the device
/// history and schedules the next due date one interval after `date`.
pub fn mark_done(
    conn: &Connection,
    id: i64,
    date: &str,
    today: &str,
    note: Option<&str>,
    who: Option<&str>,
    by: Option<i64>,
) -> Result<Done> {
    let task = get(conn, id)?;
    let date = check_date(Some(date), "date")?
        .ok_or_else(|| DbError::Invalid("date is required (YYYY-MM-DD)".into()))?;
    if date.as_str() > today {
        return Err(DbError::Invalid(
            "a task cannot be done in the future".into(),
        ));
    }
    let interval = Interval::new(task.every, task.unit);
    let next = add_interval(&date, interval)
        .ok_or_else(|| DbError::Invalid("the next due date is out of range".into()))?;
    let note = opt_trim(note);
    let description = match &note {
        Some(n) => format!("{} — {n}", task.title),
        None => task.title.clone(),
    };
    let log = crate::warranty::log_maintenance(
        conn,
        task.device_id,
        task.id,
        &LogInput {
            kind: LogKind::Maintenance,
            date: date.clone(),
            description: intervals::shorten(&description, crate::warranty::MAX_DESCRIPTION_CHARS),
            cost_cents: None,
            currency: None,
            who: who.map(str::to_owned),
        },
        by,
    )?;
    conn.execute(
        &format!(
            "UPDATE maintenance_tasks SET last_done = ?2, next_due = ?3, updated_at = {NOW_MS}
              WHERE id = ?1"
        ),
        params![id, date, next],
    )?;
    Ok(Done {
        task: get(conn, id)?,
        log,
    })
}

/// [`mark_done`] for callers that may send the same request twice (the
/// Home Assistant to-do list retries, or a double tap): when the
/// task was already marked done on `date` and that day's device-log entry
/// for it is still there, nothing is written and that entry is returned.
pub fn mark_done_once(
    conn: &Connection,
    id: i64,
    date: &str,
    today: &str,
    note: Option<&str>,
    who: Option<&str>,
    by: Option<i64>,
) -> Result<Done> {
    let task = get(conn, id)?;
    let day = check_date(Some(date), "date")?
        .ok_or_else(|| DbError::Invalid("date is required (YYYY-MM-DD)".into()))?;
    if task.last_done.as_deref() == Some(day.as_str()) {
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM device_log
                  WHERE task_id = ?1 AND date = ?2 AND kind = 'maintenance'
                  ORDER BY id DESC LIMIT 1",
                params![id, day],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(log) = existing {
            return Ok(Done {
                task,
                log: crate::warranty::log_entry(conn, log)?,
            });
        }
    }
    mark_done(conn, id, date, today, note, who, by)
}

// ------------------------------------------------------------- due list --

/// A task due soon or overdue, with its device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DueTask {
    #[serde(flatten)]
    pub task: Task,
    pub device_name: String,
    /// Days from today to `next_due` (negative: overdue).
    pub days_left: i64,
    /// The device's space.
    #[serde(skip)]
    pub space_id: i64,
}

/// Every task due on or before `until` (overdue ones included), soonest
/// first; `days_left` counts from `today`. The scheduler calls this
/// with `until = today` (due today or overdue) and keeps its own "last
/// sent" state per task and due date.
pub fn due_until(conn: &Connection, today: &str, until: &str) -> Result<Vec<DueTask>> {
    let today = check_date(Some(today), "today")?
        .ok_or_else(|| DbError::Invalid("today is required".into()))?;
    let until = check_date(Some(until), "until")?
        .ok_or_else(|| DbError::Invalid("until is required".into()))?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS}, d.name, d.space_id FROM {FROM} JOIN devices d ON d.id = t.device_id
          WHERE t.next_due <= ?1
          ORDER BY t.next_due, d.name COLLATE NOCASE, t.title COLLATE NOCASE, t.id"
    ))?;
    let rows = stmt.query_map([&until], |r| {
        Ok((task_row(r)?, r.get::<_, String>(15)?, r.get::<_, i64>(16)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task, device_name, space_id) = row?;
        let days_left = days_between(&today, &task.next_due).unwrap_or(0);
        out.push(DueTask {
            task,
            device_name,
            days_left,
            space_id,
        });
    }
    Ok(out)
}

/// Tasks due within `within_days` of `today` (and overdue ones).
pub fn due_within(conn: &Connection, today: &str, within_days: i64) -> Result<Vec<DueTask>> {
    let until = intervals::add_days(today, within_days)
        .ok_or_else(|| DbError::Invalid("today must be YYYY-MM-DD".into()))?;
    due_until(conn, today, &until)
}

// ---------------------------------------------------------- suggestions --

/// What a suggestion would create.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    Task,
    Consumable,
}

/// Where a suggestion comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionSource {
    /// A sentence on a manual page.
    Page,
    /// The device's category preset.
    Preset,
}

/// A suggested task or consumable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    /// Identifies the suggestion for approve/dismiss.
    pub key: String,
    pub kind: SuggestionKind,
    pub source: SuggestionSource,
    /// Task title or consumable name.
    pub title: String,
    /// Calendar interval (tasks; `None` for usage-only page sentences).
    pub every: Option<u32>,
    pub unit: Option<Unit>,
    /// Usage-based interval as written ("after 30 cycles").
    pub usage: Option<String>,
    /// The source sentence, verbatim from the page.
    pub quote: Option<String>,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    /// Consumables: replacement interval.
    pub interval_days: Option<u32>,
}

/// A device's preset (if its category or type has one) and its open
/// suggestions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggestions {
    pub preset: Option<PresetSummary>,
    pub suggestions: Vec<Suggestion>,
}

/// What the device page shows of the preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresetSummary {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub pinned_pages: Vec<String>,
}

/// FNV-1a, 64 bit: a stable short hash for suggestion keys.
fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The key of a page suggestion.
pub fn page_key(document_id: i64, page_no: i64, quote: &str) -> String {
    format!("page:{document_id}:{page_no}:{:016x}", fnv(quote))
}

fn decided(conn: &Connection, device_id: i64) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare("SELECT key FROM maintenance_decisions WHERE device_id = ?1")?;
    let rows = stmt.query_map([device_id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn fold(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Intervals on the pages of the documents linked to a device, page order
/// within each document (documents in display order).
fn page_intervals(conn: &Connection, device_id: i64) -> Result<Vec<(i64, i64, FoundInterval)>> {
    let mut stmt = conn.prepare(
        "SELECT p.document_id, p.page_no, p.text
           FROM device_documents dd JOIN pages p ON p.document_id = dd.document_id
          WHERE dd.device_id = ?1
          ORDER BY dd.sort, dd.created_at, dd.document_id, p.page_no",
    )?;
    let mut rows = stmt.query([device_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let (doc, page, text): (i64, i64, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        for f in extract_intervals(&text) {
            out.push((doc, page, f));
        }
    }
    Ok(out)
}

fn preset_of(conn: &Connection, device_id: i64) -> Result<Option<&'static Preset>> {
    let d = crate::devices::get(conn, device_id)?;
    Ok(presets::for_device(
        d.category.as_deref(),
        d.device_type.as_deref(),
    ))
}

/// The open suggestions of a device: page intervals first (in page order,
/// at most [`MAX_PAGE_SUGGESTIONS`], one per distinct sentence), then the
/// preset's tasks and consumables. Decided suggestions are left out, and
/// so are preset items the device already has (same title or name).
pub fn suggestions(conn: &Connection, device_id: i64) -> Result<Suggestions> {
    let preset = preset_of(conn, device_id)?;
    let decided = decided(conn, device_id)?;
    let task_titles: std::collections::HashSet<String> = for_device(conn, device_id)?
        .iter()
        .map(|t| fold(&t.title))
        .collect();
    let mut out = Vec::new();
    let mut quotes = std::collections::HashSet::new();
    for (doc, page, f) in page_intervals(conn, device_id)? {
        if out.len() >= MAX_PAGE_SUGGESTIONS {
            break;
        }
        let key = page_key(doc, page, &f.quote);
        if decided.contains(&key) || !quotes.insert(fold(&f.quote)) {
            continue;
        }
        out.push(Suggestion {
            key,
            kind: SuggestionKind::Task,
            source: SuggestionSource::Page,
            title: f.title,
            every: f.interval.map(|i| i.every),
            unit: f.interval.map(|i| i.unit),
            usage: f.usage,
            quote: Some(f.quote),
            document_id: Some(doc),
            page_no: Some(page),
            interval_days: None,
        });
    }
    if let Some(p) = preset {
        for t in &p.tasks {
            let key = format!("preset:{}:task:{}", p.id, t.key);
            if decided.contains(&key) || task_titles.contains(&fold(&t.title)) {
                continue;
            }
            out.push(Suggestion {
                key,
                kind: SuggestionKind::Task,
                source: SuggestionSource::Preset,
                title: t.title.clone(),
                every: Some(t.every),
                unit: Some(t.unit),
                usage: None,
                quote: None,
                document_id: None,
                page_no: None,
                interval_days: None,
            });
        }
        let names: std::collections::HashSet<String> =
            crate::consumables::for_device(conn, device_id)?
                .iter()
                .map(|c| fold(&c.name))
                .collect();
        for c in &p.consumables {
            let key = format!("preset:{}:consumable:{}", p.id, c.key);
            if decided.contains(&key) || names.contains(&fold(&c.name)) {
                continue;
            }
            out.push(Suggestion {
                key,
                kind: SuggestionKind::Consumable,
                source: SuggestionSource::Preset,
                title: c.name.clone(),
                every: None,
                unit: None,
                usage: None,
                quote: None,
                document_id: None,
                page_no: None,
                interval_days: c.interval_days,
            });
        }
    }
    Ok(Suggestions {
        preset: preset.map(|p| PresetSummary {
            id: p.id.clone(),
            name: p.name.clone(),
            icon: p.icon.clone(),
            pinned_pages: p.pinned_pages.clone(),
        }),
        suggestions: out,
    })
}

/// One open suggestion by key (`NotFound` when there is none, `Conflict`
/// when it was decided already).
pub fn suggestion(conn: &Connection, device_id: i64, key: &str) -> Result<Suggestion> {
    if decided(conn, device_id)?.contains(key) {
        return Err(DbError::Conflict(
            "this suggestion was already decided".into(),
        ));
    }
    suggestions(conn, device_id)?
        .suggestions
        .into_iter()
        .find(|s| s.key == key)
        .ok_or(DbError::NotFound("suggestion"))
}

/// Remembers a decision about a suggestion.
pub fn decide(
    conn: &Connection,
    device_id: i64,
    key: &str,
    approved: bool,
    by: Option<i64>,
) -> Result<()> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO maintenance_decisions (device_id, key, status, decided_by)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            device_id,
            key,
            if approved { "approved" } else { "dismissed" },
            by
        ],
    )?;
    if inserted == 0 {
        return Err(DbError::Conflict(
            "this suggestion was already decided".into(),
        ));
    }
    Ok(())
}

/// Overrides when approving a suggestion (the user's edits).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Approval {
    pub title: Option<String>,
    pub every: Option<u32>,
    pub unit: Option<Unit>,
    pub next_due: Option<String>,
    pub assignee_id: Option<i64>,
}

/// What approving created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approved {
    pub task: Option<Task>,
    pub consumable: Option<crate::consumables::Consumable>,
}

/// Approves an open suggestion: creates the task (with the user's edits;
/// a page suggestion keeps its page link) or the consumable, and remembers
/// the decision.
pub fn approve(
    conn: &Connection,
    device_id: i64,
    key: &str,
    a: &Approval,
    today: &str,
    by: Option<i64>,
) -> Result<Approved> {
    let s = suggestion(conn, device_id, key)?;
    let title = a.title.clone().unwrap_or_else(|| s.title.clone());
    let out = match s.kind {
        SuggestionKind::Task => {
            let (Some(every), Some(unit)) = (a.every.or(s.every), a.unit.or(s.unit)) else {
                return Err(DbError::Invalid(
                    "this suggestion has no calendar interval; give every and unit".into(),
                ));
            };
            let notes = s.usage.as_ref().map(|u| format!("Also: {u}"));
            let task = create(
                conn,
                device_id,
                &TaskInput {
                    title,
                    every,
                    unit,
                    next_due: a.next_due.clone(),
                    assignee_id: a.assignee_id,
                    document_id: s.document_id,
                    page_no: s.page_no,
                    notes,
                },
                today,
                Some(key),
                by,
            )?;
            Approved {
                task: Some(task),
                consumable: None,
            }
        }
        SuggestionKind::Consumable => {
            let c = crate::consumables::create(
                conn,
                device_id,
                &crate::consumables::ConsumableInput {
                    name: title,
                    interval_days: s.interval_days.map(i64::from),
                    ..Default::default()
                },
            )?;
            Approved {
                task: None,
                consumable: Some(c),
            }
        }
    };
    decide(conn, device_id, key, true, by)?;
    Ok(out)
}

/// Dismisses an open suggestion.
pub fn dismiss(conn: &Connection, device_id: i64, key: &str, by: Option<i64>) -> Result<()> {
    suggestion(conn, device_id, key)?;
    decide(conn, device_id, key, false, by)
}

// ------------------------------------------------------------ assignees --

/// Someone a task can be assigned to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Assignee {
    pub id: i64,
    pub name: String,
}

/// Enabled users who see at least one of `spaces` (admins, and members),
/// by name: a task of a space goes only to someone who can see it.
pub fn assignees(conn: &Connection, spaces: &[i64]) -> Result<Vec<Assignee>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT u.id, coalesce(nullif(trim(u.display_name), ''), u.username) AS name
           FROM users u
          WHERE u.disabled = 0
            AND (u.role = 'admin' OR EXISTS (SELECT 1 FROM space_members m
                                             WHERE m.user_id = u.id AND {}))
          ORDER BY name COLLATE NOCASE, u.id",
        crate::spaces::in_list("m.space_id", spaces)
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(Assignee {
            id: r.get(0)?,
            name: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{self, DeviceInput};
    use crate::documents::{self, NewDocument, Provenance};
    use crate::pages::{self, PageInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;
    use manualhive_core::DocType;

    fn device(conn: &Connection, name: &str, category: Option<&str>) -> i64 {
        devices::create(
            conn,
            HOME,
            &DeviceInput {
                name: name.into(),
                category: category.map(str::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn manual(conn: &Connection, device_id: i64, c: char, texts: &[&str]) -> i64 {
        let (doc, _) = documents::insert_or_get(
            conn,
            &NewDocument {
                space_id: HOME,
                sha256: c.to_string().repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: format!("{c}.pdf"),
                title: None,
                doc_type: DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap();
        for (i, text) in texts.iter().enumerate() {
            pages::upsert(
                conn,
                doc.id,
                &PageInput {
                    page_no: i as i64 + 1,
                    text: (*text).into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        documents::link(conn, device_id, doc.id).unwrap();
        doc.id
    }

    fn task(title: &str, every: u32, unit: Unit) -> TaskInput {
        TaskInput {
            title: title.into(),
            every,
            unit,
            next_due: None,
            assignee_id: None,
            document_id: None,
            page_no: None,
            notes: None,
        }
    }

    #[test]
    fn tasks_validate_and_done_advances_with_month_end_rollover() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Coffee machine", None);
        let t = create(
            &conn,
            dev,
            &task(" Descale ", 1, Unit::Month),
            "2027-01-31",
            None,
            None,
        )
        .unwrap();
        assert_eq!(t.title, "Descale");
        assert_eq!(t.next_due, "2027-02-28");
        for bad in [
            task(" ", 1, Unit::Month),
            task("x", 0, Unit::Day),
            task("x", 11, Unit::Year),
            TaskInput {
                next_due: Some("2027-02-30".into()),
                ..task("x", 1, Unit::Day)
            },
            TaskInput {
                page_no: Some(2),
                ..task("x", 1, Unit::Day)
            },
        ] {
            assert!(
                matches!(
                    create(&conn, dev, &bad, "2027-01-01", None, None),
                    Err(DbError::Invalid(_))
                ),
                "{bad:?}"
            );
        }
        assert!(matches!(
            create(
                &conn,
                dev,
                &TaskInput {
                    assignee_id: Some(999),
                    ..task("x", 1, Unit::Day)
                },
                "2027-01-01",
                None,
                None
            ),
            Err(DbError::NotFound(_))
        ));

        // Done on Jan 31 (leap year): next due Feb 29, logged in the history.
        let done = mark_done(
            &conn,
            t.id,
            "2028-01-31",
            "2028-02-01",
            Some("used tablets"),
            Some("Ann"),
            None,
        )
        .unwrap();
        assert_eq!(done.task.last_done.as_deref(), Some("2028-01-31"));
        assert_eq!(done.task.next_due, "2028-02-29");
        assert_eq!(done.log.kind, LogKind::Maintenance);
        assert_eq!(done.log.task_id, Some(t.id));
        assert_eq!(done.log.description, "Descale — used tablets");
        assert_eq!(done.log.who.as_deref(), Some("Ann"));
        assert_eq!(crate::warranty::log(&conn, dev).unwrap().len(), 1);
        assert!(matches!(
            mark_done(&conn, t.id, "2028-02-02", "2028-02-01", None, None, None),
            Err(DbError::Invalid(_))
        ));
        // Deleting the task keeps the history.
        delete(&conn, t.id).unwrap();
        assert_eq!(crate::warranty::log(&conn, dev).unwrap()[0].task_id, None);
    }

    #[test]
    fn a_task_page_must_be_in_one_of_the_devices_documents() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Dishwasher", None);
        let other = device(&conn, "Oven", None);
        let doc = manual(&conn, dev, 'a', &["Clean the filter every month.", "p2"]);
        let foreign = manual(&conn, other, 'b', &["Clean the oven every month."]);
        documents::set_pdf_info(&conn, doc, 2, None).unwrap();
        let at = |document_id: i64, page_no: Option<i64>| TaskInput {
            document_id: Some(document_id),
            page_no,
            ..task("Clean the filter", 1, Unit::Month)
        };
        let invalid = |r: Result<Task>| matches!(r, Err(DbError::Invalid(_)));
        // Another device's manual, page 0, past the end.
        assert!(invalid(create(
            &conn,
            dev,
            &at(foreign, Some(1)),
            "2027-01-01",
            None,
            None
        )));
        assert!(invalid(create(
            &conn,
            dev,
            &at(foreign, None),
            "2027-01-01",
            None,
            None
        )));
        assert!(invalid(create(
            &conn,
            dev,
            &at(doc, Some(0)),
            "2027-01-01",
            None,
            None
        )));
        assert!(invalid(create(
            &conn,
            dev,
            &at(doc, Some(-1)),
            "2027-01-01",
            None,
            None
        )));
        assert!(invalid(create(
            &conn,
            dev,
            &at(doc, Some(3)),
            "2027-01-01",
            None,
            None
        )));
        let t = create(&conn, dev, &at(doc, Some(2)), "2027-01-01", None, None).unwrap();
        assert_eq!((t.document_id, t.page_no), (Some(doc), Some(2)));
        assert!(invalid(update(&conn, t.id, &at(foreign, Some(1)))));
        // Unlinking the manual later does not lock the task: it can still be
        // edited while it keeps pointing at that manual.
        documents::unlink(&conn, dev, doc).unwrap();
        let mut input = at(doc, Some(1));
        input.title = "Clean the filters".into();
        assert_eq!(
            update(&conn, t.id, &input).unwrap().title,
            "Clean the filters"
        );
    }

    #[test]
    fn due_list_counts_from_today() {
        let conn = crate::open_in_memory().unwrap();
        let a = device(&conn, "Boiler", None);
        let b = device(&conn, "Alarm", None);
        let mk = |dev, title: &str, due: &str| {
            create(
                &conn,
                dev,
                &TaskInput {
                    next_due: Some(due.into()),
                    ..task(title, 1, Unit::Month)
                },
                "2026-12-09",
                None,
                None,
            )
            .unwrap()
        };
        mk(a, "Service", "2026-12-01");
        mk(b, "Test", "2026-12-20");
        mk(b, "Battery", "2027-06-01");
        let due = due_within(&conn, "2026-12-09", 14).unwrap();
        let shape: Vec<(&str, &str, i64)> = due
            .iter()
            .map(|d| (d.device_name.as_str(), d.task.title.as_str(), d.days_left))
            .collect();
        assert_eq!(shape, [("Boiler", "Service", -8), ("Alarm", "Test", 11)]);
        assert_eq!(
            due_until(&conn, "2026-12-09", "2026-12-09").unwrap().len(),
            1
        );
    }

    #[test]
    fn page_suggestions_quote_the_page_and_decisions_stick() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Espresso", None);
        let doc = manual(
            &conn,
            dev,
            'a',
            &[
                "Welcome. Press the button to start.",
                "Care\n\nDescale every 3 months. Clean the brewing unit after 30 cycles.",
            ],
        );
        let s = suggestions(&conn, dev).unwrap();
        assert!(s.preset.is_none());
        assert_eq!(s.suggestions.len(), 2);
        let descale = &s.suggestions[0];
        assert_eq!(descale.quote.as_deref(), Some("Descale every 3 months."));
        assert_eq!((descale.document_id, descale.page_no), (Some(doc), Some(2)));
        assert_eq!((descale.every, descale.unit), (Some(3), Some(Unit::Month)));
        let page = pages::get(&conn, doc, 2).unwrap();
        assert!(page.text.contains(descale.quote.as_deref().unwrap()));
        let usage = &s.suggestions[1];
        assert_eq!(usage.every, None);
        assert_eq!(usage.usage.as_deref(), Some("after 30 cycles"));

        // Usage-only needs an interval from the user.
        assert!(matches!(
            approve(
                &conn,
                dev,
                &usage.key,
                &Approval::default(),
                "2026-12-09",
                None
            ),
            Err(DbError::Invalid(_))
        ));
        let ok = approve(
            &conn,
            dev,
            &descale.key,
            &Approval::default(),
            "2026-12-09",
            None,
        )
        .unwrap();
        let t = ok.task.unwrap();
        assert_eq!(t.next_due, "2027-03-09");
        assert_eq!((t.document_id, t.page_no), (Some(doc), Some(2)));
        assert_eq!(t.source_key.as_deref(), Some(descale.key.as_str()));
        assert!(matches!(
            approve(
                &conn,
                dev,
                &descale.key,
                &Approval::default(),
                "2026-12-09",
                None
            ),
            Err(DbError::Conflict(_))
        ));
        dismiss(&conn, dev, &usage.key, None).unwrap();
        assert!(suggestions(&conn, dev).unwrap().suggestions.is_empty());
        assert!(matches!(
            dismiss(&conn, dev, "page:1:1:0", None),
            Err(DbError::NotFound(_))
        ));
    }

    #[test]
    fn presets_suggest_once_and_are_idempotent() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Kitchen dishwasher", Some("Geschirrspüler"));
        let first = suggestions(&conn, dev).unwrap();
        assert_eq!(first, suggestions(&conn, dev).unwrap());
        let p = first.preset.as_ref().unwrap();
        assert_eq!(p.id, "dishwasher");
        let preset = presets::get("dishwasher").unwrap();
        assert_eq!(
            first.suggestions.len(),
            preset.tasks.len() + preset.consumables.len()
        );
        let filter = first
            .suggestions
            .iter()
            .find(|s| s.key == "preset:dishwasher:task:clean-filter")
            .unwrap();
        let salt = first
            .suggestions
            .iter()
            .find(|s| s.kind == SuggestionKind::Consumable && s.title == "Dishwasher salt")
            .unwrap();
        let approved = approve(
            &conn,
            dev,
            &filter.key,
            &Approval {
                title: Some("Clean the filter".into()),
                ..Default::default()
            },
            "2026-12-09",
            None,
        )
        .unwrap();
        assert_eq!(approved.task.unwrap().next_due, "2027-01-09");
        approve(
            &conn,
            dev,
            &salt.key,
            &Approval::default(),
            "2026-12-09",
            None,
        )
        .unwrap();

        // Changing the category away and back offers the same items again,
        // minus the decided ones: nothing is created twice.
        let mut d = devices::get(&conn, dev).unwrap();
        for cat in ["Toaster", "dishwasher", "Dishwasher"] {
            d.category = Some(cat.into());
            devices::update(
                &conn,
                dev,
                &DeviceInput {
                    name: d.name.clone(),
                    category: d.category.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let again = suggestions(&conn, dev).unwrap();
        assert_eq!(again.suggestions.len(), first.suggestions.len() - 2);
        assert!(
            again
                .suggestions
                .iter()
                .all(|s| s.key != filter.key && s.key != salt.key)
        );
        assert_eq!(for_device(&conn, dev).unwrap().len(), 1);
        assert_eq!(crate::consumables::for_device(&conn, dev).unwrap().len(), 1);

        // A task the user added by hand hides the preset task of that name.
        create(
            &conn,
            dev,
            &task("run a machine-care programme", 2, Unit::Month),
            "2026-12-09",
            None,
            None,
        )
        .unwrap();
        assert!(
            suggestions(&conn, dev)
                .unwrap()
                .suggestions
                .iter()
                .all(|s| s.key != "preset:dishwasher:task:machine-care")
        );
    }

    #[test]
    fn assignees_are_enabled_users() {
        let conn = crate::open_in_memory().unwrap();
        crate::users::create(
            &conn,
            "zoe",
            Some("Zoë"),
            "x",
            manualhive_core::Role::Editor,
        )
        .unwrap();
        let bob =
            crate::users::create(&conn, "bob", None, "x", manualhive_core::Role::Reader).unwrap();
        assert_eq!(
            assignees(&conn, &[crate::spaces::DEFAULT_SPACE_ID])
                .unwrap()
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["bob", "Zoë"]
        );
        crate::users::update(
            &conn,
            bob.id,
            &crate::users::UserUpdate {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            assignees(&conn, &[crate::spaces::DEFAULT_SPACE_ID])
                .unwrap()
                .len(),
            1
        );
        // A second space: only its members (and admins) are listed.
        let flat = crate::spaces::create(&conn, "Flat").unwrap().id;
        assert!(assignees(&conn, &[flat]).unwrap().is_empty());
        crate::users::create(&conn, "ann", None, "x", manualhive_core::Role::Admin).unwrap();
        assert_eq!(
            assignees(&conn, &[flat])
                .unwrap()
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["ann"]
        );
    }
}
