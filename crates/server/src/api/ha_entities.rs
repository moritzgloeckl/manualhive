//! The Home Assistant integration's summary: one compact JSON for
//! the custom integration in `integrations/home-assistant/`, which turns it
//! into its own entities (warranty sensors per device with a manual,
//! household counts, a to-do list of reminders) and polls it once per
//! interval with `If-None-Match`.
//!
//! `GET /api/ha/summary`: signed-in readers (not the home-network guest)
//! and API tokens of the `home-assistant` scope
//! ([`crate::auth::HOME_ASSISTANT_ROUTES`]), which may use no other route
//! except marking a reminder done (`POST /api/tasks/{id}/done`).
//!
//! What it never contains: receipts, warranty papers or links (not even
//! as pinned pages), prices, currencies, sellers, warranty notes, custom
//! fields, serial numbers, assignees or task notes. Devices are those the
//! caller may see in the app: those in the caller's spaces.
//!
//! Links: every item carries an app `path` (`/device/12`,
//! `/view/3#page=4`) and an absolute `url` on [`Summary::base_url`] (the
//! public base URL when saved, else the address the request was sent to,
//! with the Ingress prefix behind a trusted proxy). The Lovelace card
//! opens `path` through Home Assistant Ingress when it can.

use std::collections::{HashMap, HashSet};

use axum::body::Body;
use axum::extract::State;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_db::maintenance::{self, DueTask};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{devices, pins, settings};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{ApiError, db};
use crate::AppState;
use crate::auth::ReaderUser;

/// Bumped when a field changes meaning or goes away (new fields do not).
pub const SCHEMA_VERSION: u32 = 1;

/// The summary (see the module docs).
#[derive(Debug, Serialize)]
pub struct Summary {
    pub schema: u32,
    /// This server's random id ([`settings::instance_id`]): the integration's
    /// unique id, the same whichever address reaches the server.
    pub instance_id: String,
    /// The server's version.
    pub version: &'static str,
    /// Today on the server (`YYYY-MM-DD`): `days_left` counts from it.
    pub today: String,
    /// Where `url`s point (no trailing slash; empty when unknown).
    pub base_url: String,
    pub counts: Counts,
    /// Devices with a manual, by name.
    pub devices: Vec<HaDevice>,
    /// Every reminder (maintenance task), soonest due first.
    pub reminders: Vec<Reminder>,
}

#[derive(Debug, Serialize)]
pub struct Counts {
    pub devices: usize,
    pub devices_with_manual: usize,
    pub devices_without_manual: usize,
    pub reminders: usize,
    /// Due today or overdue.
    pub reminders_due: usize,
    /// Of those, overdue (due before today).
    pub reminders_overdue: usize,
}

#[derive(Debug, Serialize)]
pub struct HaDevice {
    pub id: i64,
    pub name: String,
    /// "House › Kitchen".
    pub location: Option<String>,
    /// `YYYY-MM-DD`.
    pub warranty_end: Option<String>,
    /// Manuals and similar documents (no receipts, warranty papers or links).
    pub manuals: usize,
    pub path: String,
    pub url: String,
    pub pins: Vec<Pin>,
    pub next_reminder: Option<NextReminder>,
}

#[derive(Debug, Serialize)]
pub struct Pin {
    pub title: String,
    pub document_id: i64,
    pub page: i64,
    pub path: String,
    pub url: String,
}

#[derive(Debug, Serialize)]
pub struct NextReminder {
    pub id: i64,
    pub title: String,
    /// `YYYY-MM-DD`.
    pub due: String,
    /// Negative: overdue.
    pub days_left: i64,
}

#[derive(Debug, Serialize)]
pub struct Reminder {
    pub id: i64,
    pub title: String,
    pub device_id: i64,
    pub device_name: String,
    /// `YYYY-MM-DD`.
    pub due: String,
    pub days_left: i64,
    /// `overdue`, `due` (today) or `upcoming`.
    pub status: &'static str,
    /// `YYYY-MM-DD`.
    pub last_done: Option<String>,
    /// "every `every` `unit`s".
    pub every: u32,
    pub unit: &'static str,
    pub path: String,
    pub url: String,
}

/// Every location's path ("House › Kitchen").
fn location_paths(conn: &Connection) -> Result<HashMap<i64, String>, ApiError> {
    let all = manualhive_db::locations::all(conn)?;
    let by_id: HashMap<i64, &manualhive_db::locations::Location> =
        all.iter().map(|l| (l.id, l)).collect();
    let mut out = HashMap::new();
    for l in &all {
        let mut names = vec![l.name.clone()];
        let mut seen = HashSet::from([l.id]);
        let mut p = l.parent_id;
        while let Some(id) = p {
            let Some(parent) = by_id.get(&id) else { break };
            if !seen.insert(id) {
                break;
            }
            names.insert(0, parent.name.clone());
            p = parent.parent_id;
        }
        out.insert(l.id, names.join(" › "));
    }
    Ok(out)
}

/// Per device, its documents that are neither receipts, warranty papers
/// nor links.
fn manual_counts(
    conn: &Connection,
    excluded: &HashSet<i64>,
) -> Result<HashMap<i64, usize>, ApiError> {
    let mut stmt = conn.prepare("SELECT device_id, document_id FROM device_documents")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out: HashMap<i64, usize> = HashMap::new();
    for row in rows {
        let (device, document) = row?;
        if !excluded.contains(&document) {
            *out.entry(device).or_default() += 1;
        }
    }
    Ok(out)
}

/// Builds the summary; `base` is where links point (no trailing slash).
/// Only devices and reminders of `spaces` are listed (the token
/// owner's spaces).
pub fn build(conn: &Connection, base: &str, spaces: &[i64]) -> Result<Summary, ApiError> {
    let today = maintenance::today(conn)?;
    // Receipts, warranty papers and links: never shown, not even as pins.
    let excluded: HashSet<i64> = manualhive_db::ai_text::unreadable_documents(conn)?
        .into_iter()
        .collect();
    let paths = location_paths(conn)?;
    let manuals = manual_counts(conn, &excluded)?;
    let tasks: Vec<DueTask> = maintenance::due_until(conn, &today, "9999-12-31")?
        .into_iter()
        .filter(|t| spaces.contains(&t.space_id))
        .collect();
    let mut next: HashMap<i64, &DueTask> = HashMap::new();
    for t in &tasks {
        // Soonest first: the first one seen is the next.
        next.entry(t.task.device_id).or_insert(t);
    }
    let all = devices::list_in(conn, spaces, None)?;
    let mut out = Vec::new();
    for d in &all {
        let count = manuals.get(&d.id).copied().unwrap_or(0);
        if count == 0 {
            continue;
        }
        let pins = pins::for_device(conn, d.id)?
            .into_iter()
            .filter(|p| !excluded.contains(&p.document_id))
            .map(|p| {
                let path = format!("/view/{}#page={}", p.document_id, p.page_no);
                Pin {
                    url: format!("{base}{path}"),
                    path,
                    title: p.title,
                    document_id: p.document_id,
                    page: p.page_no,
                }
            })
            .collect();
        let path = format!("/device/{}", d.id);
        out.push(HaDevice {
            id: d.id,
            name: d.name.clone(),
            location: d.location_id.and_then(|l| paths.get(&l).cloned()),
            warranty_end: d.warranty_end.clone(),
            manuals: count,
            url: format!("{base}{path}"),
            path,
            pins,
            next_reminder: next.get(&d.id).map(|t| NextReminder {
                id: t.task.id,
                title: t.task.title.clone(),
                due: t.task.next_due.clone(),
                days_left: t.days_left,
            }),
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    let reminders: Vec<Reminder> = tasks
        .into_iter()
        .map(|t| {
            let path = format!("/device/{}", t.task.device_id);
            Reminder {
                status: match t.days_left {
                    d if d < 0 => "overdue",
                    0 => "due",
                    _ => "upcoming",
                },
                id: t.task.id,
                title: t.task.title,
                device_id: t.task.device_id,
                device_name: t.device_name,
                due: t.task.next_due,
                days_left: t.days_left,
                last_done: t.task.last_done,
                every: t.task.every,
                unit: t.task.unit.as_str(),
                url: format!("{base}{path}"),
                path,
            }
        })
        .collect();
    let counts = Counts {
        devices: all.len(),
        devices_with_manual: out.len(),
        devices_without_manual: all.len() - out.len(),
        reminders: reminders.len(),
        reminders_due: reminders.iter().filter(|r| r.days_left <= 0).count(),
        reminders_overdue: reminders.iter().filter(|r| r.days_left < 0).count(),
    };
    Ok(Summary {
        schema: SCHEMA_VERSION,
        instance_id: settings::instance_id(conn)?,
        version: manualhive_core::VERSION,
        today,
        base_url: base.to_owned(),
        counts,
        devices: out,
        reminders,
    })
}

/// A strong ETag of the body.
fn etag_of(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// Whether `If-None-Match` names `etag` (weak comparison, `*` matches).
fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == "*" || t == etag)
}

/// `GET /api/ha/summary` (see the module docs): `ETag` on every answer,
/// 304 without a body when `If-None-Match` names it.
pub async fn summary(
    user: ReaderUser,
    State(state): State<AppState>,
    parts: Parts,
) -> Result<Response, ApiError> {
    let public = db(&state, |conn| {
        Ok(settings::get::<String>(
            conn,
            super::labels::PUBLIC_BASE_URL,
        )?)
    })
    .await?;
    let trusted = crate::auth::peer_addr(&parts)
        .is_some_and(|p| crate::auth::is_trusted_proxy(p, &state.config.trusted_proxies));
    let target = crate::lan::request_target(&parts, &state);
    let base = crate::mcp::link_base(&parts, trusted, target.as_ref(), public.as_deref());
    let spaces = user.spaces.readable();
    let summary = db(&state, move |conn| build(conn, &base, &spaces)).await?;
    let body = serde_json::to_vec(&summary).map_err(ApiError::internal)?;
    let etag = etag_of(&body);
    let etag_value = HeaderValue::from_str(&etag).map_err(ApiError::internal)?;
    let cache = HeaderValue::from_static("private, no-cache");
    if not_modified(&parts.headers, &etag) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [(header::ETAG, etag_value), (header::CACHE_CONTROL, cache)],
        )
            .into_response());
    }
    Ok((
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::ETAG, etag_value),
            (header::CACHE_CONTROL, cache),
        ],
        Body::from(body),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_none_match_compares_weakly_and_lists() {
        let mut h = HeaderMap::new();
        assert!(!not_modified(&h, "\"ab\""));
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"x\", W/\"ab\""),
        );
        assert!(not_modified(&h, "\"ab\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(not_modified(&h, "\"zz\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"ab2\""));
        assert!(!not_modified(&h, "\"ab\""));
    }

    #[test]
    fn etags_are_quoted_hex() {
        let e = etag_of(b"{}");
        assert_eq!(e.len(), 34);
        assert!(e.starts_with('"') && e.ends_with('"'));
        assert_ne!(e, etag_of(b"{ }"));
    }
}
