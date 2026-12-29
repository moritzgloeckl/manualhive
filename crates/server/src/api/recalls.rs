//! Recall alerts, see [`crate::recall`]:
//!
//! * `GET /api/devices/{id}/recalls` (readers): the device's confirmed
//!   recalls; for editors of its space also the open suggestions.
//! * `GET /api/recalls?status=suggested|confirmed|dismissed` (editors;
//!   `dismissed` admins only): suggestions (default), confirmed or
//!   dismissed recalls on devices of the spaces the caller edits.
//! * `POST /api/recall-matches/{id}/confirm` / `…/dismiss` (editors of the
//!   device's space). A dismissed recall is never suggested again for
//!   that device; a confirmed one can still be dismissed (a mistake).
//! * `POST /api/recall-matches/{id}/restore` (admins): a dismissed match
//!   becomes an open suggestion again (a wrong dismissal can be undone).
//! * `GET/PUT /api/settings/recalls` (admins): the sources and the state of
//!   each (last success, last error).
//! * `POST /api/recalls/check` (admins): check now, in the background; 403
//!   while the `recall` switch is off, 429 within ten minutes of the last
//!   one or while one runs.
//!
//! Guests of share links and technician passes never see recalls (their
//! pages are built elsewhere and do not include them); MCP and Home
//! Assistant expose nothing.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_core::Role;
use manualhive_db::devices;
use manualhive_db::outbound::{self, RECALL};
use manualhive_db::recalls::{self, Decision, RecallMatchView, RecallSettings, Source};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, CurrentUser, EditorUser, ReaderUser};
use crate::recall::RunError;

/// Spaces where `user` may review suggestions (its role is editor or
/// admin and it edits the space), among those it views.
fn review_spaces(user: &CurrentUser) -> Vec<i64> {
    if !user.user.role.allows(Role::Editor) {
        return Vec::new();
    }
    user.spaces
        .view()
        .into_iter()
        .filter(|s| user.spaces.can_write(*s))
        .collect()
}

#[derive(Debug, Serialize)]
pub struct DeviceRecalls {
    /// The caller may confirm and dismiss (and sees suggestions).
    pub can_review: bool,
    /// Confirmed first, then suggestions (strongest first).
    pub items: Vec<RecallMatchView>,
}

/// `GET /api/devices/{id}/recalls`.
pub async fn of_device(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DeviceRecalls>, ApiError> {
    let editor = user.user.role.allows(Role::Editor);
    let spaces = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            let d = devices::get(conn, id)?;
            let can_review = editor && spaces.can_write(d.space_id);
            Ok(DeviceRecalls {
                can_review,
                items: recalls::of_device(conn, id, can_review)?,
            })
        })
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RecallList {
    /// The `recall` outbound switch.
    pub enabled: bool,
    pub items: Vec<RecallMatchView>,
}

/// `GET /api/recalls?status=`.
pub async fn list(
    user: EditorUser,
    State(state): State<AppState>,
    query: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<RecallList>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let status = p.status.unwrap_or_else(|| "suggested".into());
    if !matches!(status.as_str(), "suggested" | "confirmed" | "dismissed") {
        return Err(ApiError::bad_request(
            "status must be suggested, confirmed or dismissed",
        ));
    }
    if status == "dismissed" && !user.user.role.allows(Role::Admin) {
        return Err(ApiError::forbidden("only admins see dismissed recalls"));
    }
    let spaces = review_spaces(&user);
    Ok(Json(
        db(&state, move |conn| {
            Ok(RecallList {
                enabled: outbound::feature_enabled(conn, RECALL)?,
                items: recalls::list(conn, &status, &spaces)?,
            })
        })
        .await?,
    ))
}

async fn decide(
    user: CurrentUser,
    state: AppState,
    id: i64,
    d: Decision,
) -> Result<Json<RecallMatchView>, ApiError> {
    let spaces = user.spaces.clone();
    let by = user.user.id;
    let v = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let m = recalls::get(tx, id)?;
            spaces.check_write(m.space_id)?;
            Ok(recalls::decide(tx, id, d, Some(by))?)
        })
    })
    .await?;
    tracing::info!(
        by = %user.user.username,
        recall_match = id,
        status = %v.status,
        "recall suggestion decided"
    );
    Ok(Json(v))
}

/// `POST /api/recall-matches/{id}/confirm`.
pub async fn confirm(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<RecallMatchView>, ApiError> {
    decide(user.0, state, id, Decision::Confirm).await
}

/// `POST /api/recall-matches/{id}/dismiss`.
pub async fn dismiss(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<RecallMatchView>, ApiError> {
    decide(user.0, state, id, Decision::Dismiss).await
}

/// `POST /api/recall-matches/{id}/restore` (admins).
pub async fn restore(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<RecallMatchView>, ApiError> {
    decide(user.0, state, id, Decision::Restore).await
}

#[derive(Debug, Serialize)]
pub struct SourceStatus {
    pub source: Source,
    /// "U.S. CPSC", "European Commission – Safety Gate".
    pub attribution: &'static str,
    pub enabled: bool,
    pub last_attempt_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_count: i64,
    /// `false`: the last attempt failed ("source unavailable").
    pub available: bool,
}

#[derive(Debug, Serialize)]
pub struct RecallStatus {
    /// The `recall` outbound switch.
    pub enabled: bool,
    pub settings: RecallSettings,
    pub running: bool,
    /// A due run waits for document processing to finish (it runs anyway
    /// once two days late).
    pub waiting: bool,
    pub last_run_at: Option<i64>,
    pub next_run_at: Option<i64>,
    /// Notices stored.
    pub stored: i64,
    /// Open suggestions (all spaces).
    pub open_suggestions: i64,
    pub sources: Vec<SourceStatus>,
}

fn status(
    conn: &manualhive_db::rusqlite::Connection,
    running: bool,
    waiting: bool,
) -> Result<RecallStatus, ApiError> {
    let settings = recalls::settings(conn)?;
    let st = recalls::state(conn)?;
    let all: Vec<i64> = manualhive_db::spaces::list(conn)?
        .into_iter()
        .map(|s| s.id)
        .collect();
    Ok(RecallStatus {
        enabled: outbound::feature_enabled(conn, RECALL)?,
        settings,
        running,
        waiting: waiting && !running,
        last_run_at: st.last_run_at,
        next_run_at: st.next_run_at,
        stored: recalls::count(conn)?,
        open_suggestions: recalls::open_count(conn, &all)?,
        sources: Source::ALL
            .into_iter()
            .map(|s| {
                let x = st.source(s);
                SourceStatus {
                    source: s,
                    attribution: s.attribution(),
                    enabled: settings.enabled(s),
                    last_attempt_at: x.last_attempt_at,
                    last_success_at: x.last_success_at,
                    last_error: x.last_error.clone(),
                    last_count: x.last_count,
                    available: x.last_error.is_none(),
                }
            })
            .collect(),
    })
}

/// `GET /api/settings/recalls`.
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<RecallStatus>, ApiError> {
    let (running, waiting) = (state.recall.is_running(), state.recall.is_waiting());
    Ok(Json(
        db(&state, move |conn| status(conn, running, waiting)).await?,
    ))
}

/// `PUT /api/settings/recalls` `{cpsc, safety_gate}`.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<RecallSettings>,
) -> Result<Json<RecallStatus>, ApiError> {
    let (running, waiting) = (state.recall.is_running(), state.recall.is_waiting());
    let out = db(&state, move |conn| {
        recalls::set_settings(conn, &input)?;
        status(conn, running, waiting)
    })
    .await?;
    tracing::info!(
        by = %user.user.username,
        cpsc = out.settings.cpsc,
        safety_gate = out.settings.safety_gate,
        "recall sources set"
    );
    Ok(Json(out))
}

#[derive(Debug, Serialize)]
pub struct Started {
    pub started: bool,
}

/// `POST /api/recalls/check`: 202.
pub async fn check(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<Started>), ApiError> {
    state
        .recall
        .request(user.user.id)
        .await
        .map_err(|e| match e {
            RunError::Disabled => ApiError::forbidden_code(
                "feature_disabled",
                "Recall checks are switched off (outbound feature recall)",
            ),
            RunError::Busy => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "check_running",
                "a recall check is running",
            )
            .with_retry_after(std::time::Duration::from_secs(60)),
            RunError::TooSoon(wait) => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "recalls were checked a few minutes ago; try again later",
            )
            .with_retry_after(wait),
            RunError::Internal(m) => ApiError::internal(m),
        })?;
    tracing::info!(by = %user.user.username, "recall check started");
    Ok((StatusCode::ACCEPTED, Json(Started { started: true })))
}
