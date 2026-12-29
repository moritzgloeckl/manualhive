//! Maintenance: recurring tasks per device, "done" (logged in the
//! device history, next due date scheduled), suggestions from manual pages
//! and category presets (approve with edits, or dismiss), the due/overdue
//! list for Home, the presets and who tasks can be assigned to.
//!
//! Readers read everything; editors change.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_core::presets::{self, Preset};
use manualhive_db::devices;
use manualhive_db::maintenance::{
    self, Approval, Approved, Assignee, Done, DueTask, Suggestions, Task, TaskInput,
};
use serde::Deserialize;

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AuthVia, EditorUser, ReaderUser, ReminderDoer};

/// `GET /api/devices/{id}/tasks`: soonest due first.
pub async fn list(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Task>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            Ok(maintenance::for_device(conn, id)?)
        })
        .await?,
    ))
}

/// `POST /api/devices/{id}/tasks` `{title, every, unit, next_due?,
/// assignee_id?, document_id?, page_no?, notes?}`: 201. Without `next_due`
/// it is first due one interval from today.
pub async fn create(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<TaskInput>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let by = user.user.id;
    let t = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let today = maintenance::today(tx)?;
            Ok(maintenance::create(tx, id, &req, &today, None, Some(by))?)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(t)))
}

/// `PUT /api/tasks/{id}`: replaces the fields (`next_due` stays when absent).
pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<TaskInput>,
) -> Result<Json<Task>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(maintenance::update(tx, id, &req)?))
        })
        .await?,
    ))
}

/// `DELETE /api/tasks/{id}` (204); its history entries stay.
pub async fn delete(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(maintenance::delete(tx, id)?))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DoneRequest {
    /// `YYYY-MM-DD`, not in the future; default today.
    date: Option<String>,
    note: Option<String>,
}

/// `POST /api/tasks/{id}/done` `{date?, note?}`: logs it in the device
/// history (kind `maintenance`, by the signed-in user) and schedules the
/// next due date one interval after `date`. Editors, and `home-assistant`
/// tokens whose owner is an editor (the Home Assistant to-do list:
/// logged as "<owner> (Home Assistant)"; a repeat for the same task and
/// date from Home Assistant adds no second log entry).
pub async fn done(
    ReminderDoer(user): ReminderDoer,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    body: axum::body::Bytes,
) -> Result<Json<Done>, ApiError> {
    // The body is optional (`{}` or nothing: done today).
    let req: DoneRequest = if body.iter().all(u8::is_ascii_whitespace) {
        DoneRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    let by = user.user.id;
    let who = user
        .user
        .display_name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| user.user.username.clone());
    let from_ha = matches!(user.via, AuthVia::HomeAssistant { .. });
    let who = if from_ha {
        format!("{who} (Home Assistant)")
    } else {
        who
    };
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                let today = maintenance::today(tx)?;
                let date = req.date.clone().unwrap_or_else(|| today.clone());
                // Home Assistant may send the same "done" twice (a retry, a
                // double tap): the second one adds no log entry.
                let mark = if from_ha {
                    maintenance::mark_done_once
                } else {
                    maintenance::mark_done
                };
                Ok(mark(
                    tx,
                    id,
                    &date,
                    &today,
                    req.note.as_deref(),
                    Some(&who),
                    Some(by),
                )?)
            })
        })
        .await?,
    ))
}

/// Most days `within_days` may look ahead (a year).
pub const MAX_DUE_DAYS: i64 = 366;
/// What "due soon" means on Home.
pub const DEFAULT_DUE_DAYS: i64 = 14;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DueQuery {
    within_days: Option<i64>,
}

/// `GET /api/maintenance/due?within_days=14`: overdue tasks and tasks due
/// within that many days, soonest first, with `days_left` (negative:
/// overdue).
pub async fn due(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<DueQuery>, QueryRejection>,
) -> Result<Json<Vec<DueTask>>, ApiError> {
    let view = user.spaces.view();
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let days = q.within_days.unwrap_or(DEFAULT_DUE_DAYS);
    if !(0..=MAX_DUE_DAYS).contains(&days) {
        return Err(ApiError::bad_request(format!(
            "within_days must be between 0 and {MAX_DUE_DAYS}"
        )));
    }
    Ok(Json(
        db(&state, move |conn| {
            let today = maintenance::today(conn)?;
            let mut due = maintenance::due_within(conn, &today, days)?;
            due.retain(|t| view.contains(&t.space_id));
            Ok(due)
        })
        .await?,
    ))
}

/// `GET /api/devices/{id}/task-suggestions`: the device's preset (if any)
/// and the open suggestions: intervals quoted from its manuals' pages, then
/// the preset's tasks and consumables.
pub async fn suggestions(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Suggestions>, ApiError> {
    Ok(Json(
        db(&state, move |conn| Ok(maintenance::suggestions(conn, id)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveRequest {
    key: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    every: Option<u32>,
    #[serde(default)]
    unit: Option<manualhive_core::intervals::Unit>,
    #[serde(default)]
    next_due: Option<String>,
    #[serde(default)]
    assignee_id: Option<i64>,
}

/// `POST /api/devices/{id}/task-suggestions/approve` `{key, title?, every?,
/// unit?, next_due?, assignee_id?}`: 201 with the created task (or
/// consumable). 409 when it was decided already.
pub async fn approve(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<ApproveRequest>,
) -> Result<(StatusCode, Json<Approved>), ApiError> {
    let by = user.user.id;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let today = maintenance::today(tx)?;
            let edits = Approval {
                title: req.title.clone(),
                every: req.every,
                unit: req.unit,
                next_due: req.next_due.clone(),
                assignee_id: req.assignee_id,
            };
            Ok(maintenance::approve(
                tx,
                id,
                &req.key,
                &edits,
                &today,
                Some(by),
            )?)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DismissRequest {
    key: String,
}

/// `POST /api/devices/{id}/task-suggestions/dismiss` `{key}` (204).
pub async fn dismiss(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<DismissRequest>,
) -> Result<StatusCode, ApiError> {
    let by = user.user.id;
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(maintenance::dismiss(tx, id, &req.key, Some(by))?)
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/presets`: the category presets (icon, pinned-page names,
/// tasks, consumables).
pub async fn list_presets(_: ReaderUser) -> Json<&'static [Preset]> {
    Json(presets::all())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssigneeQuery {
    /// The device whose task is being assigned.
    pub device: Option<i64>,
    /// The space whose task is being assigned.
    pub space: Option<i64>,
}

/// `GET /api/assignees?device=&space=`: enabled users a task can be
/// assigned to (id and name only): those who see the device's space (or
/// `space`); without either, those who share one of the caller's spaces.
/// 404 for a device or space the caller cannot see.
pub async fn assignees(
    user: ReaderUser,
    State(state): State<AppState>,
    q: Result<Query<AssigneeQuery>, QueryRejection>,
) -> Result<Json<Vec<Assignee>>, ApiError> {
    let Query(q) = q.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let access = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            let spaces = match (q.device, q.space) {
                (Some(d), _) => {
                    let space = manualhive_db::spaces::of_device(conn, d)?
                        .filter(|s| access.can_read(*s))
                        .ok_or_else(|| ApiError::not_found("device not found"))?;
                    vec![space]
                }
                (None, Some(s)) => {
                    access.check_read(s)?;
                    vec![s]
                }
                (None, None) => access.view(),
            };
            Ok(maintenance::assignees(conn, &spaces)?)
        })
        .await?,
    ))
}
