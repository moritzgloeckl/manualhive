//! Slim edition: `POST /api/devices/{id}/slim` starts a job,
//! `GET /api/slim/{id}` reports its progress and, when done, the page map
//! (`result`), `GET /api/slim/{id}/file` fetches the PDF
//! (create-then-fetch). See [`crate::slim`] for what goes in.
//!
//! Roles: anyone signed in who can see the device may make one, readers
//! too (global readers and space readers): a slim edition changes
//! nothing and holds only pages they can already open, from documents in
//! their spaces. Home-network guests cannot (the LAN reader only
//! reads; this is a POST), and neither can share-link guests (their pages
//! are under `/s`). A job and its file are visible to the user who started
//! it (and to admins) for an hour. Jobs share the print & handover slot:
//! one binder, bundle, kit or slim edition at a time, and a non-admin may
//! start at most [`SLIM_PER_HOUR`] slim editions an hour (429
//! `rate_limited`), so no one keeps the slot for themselves.

use std::time::Instant;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use manualhive_core::Role;

use super::ownership::{SPACE_MARGIN, require_space};
use super::warranty::disposition;
use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::ReaderUser;
use crate::handover::{JobStatus, Kind, SLIM_PER_HOUR, StartError};
use crate::ownership::backup::available_space;
use crate::slim::{self, Options};

/// `POST /api/devices/{id}/slim` `{languages?, leave_out_safety?}`: 202
/// with the job's status; 409 `busy` while another print job runs; 429
/// `rate_limited` (with `Retry-After`) after [`SLIM_PER_HOUR`] slim
/// editions in an hour (admins excepted); 422 `nothing_to_include` when
/// there are no pages to put in.
pub async fn start(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(device_id): ApiPath<i64>,
    ApiJson(opts): ApiJson<Options>,
) -> Result<(StatusCode, Json<JobStatus>), ApiError> {
    if !manualhive_ingest::pdf::available() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "pdfium_unavailable",
            "PDF processing is not available on this server",
        ));
    }
    let limited = user.user.role != Role::Admin;
    if limited && let Err(wait) = state.handover.slim_allowed(user.user.id, Instant::now()) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!(
                "you made {SLIM_PER_HOUR} slim editions in the last hour; the print slot is \
                 shared, so try again later"
            ),
        )
        .with_retry_after(wait.max(std::time::Duration::from_secs(1))));
    }
    let kind = Kind::Slim { device_id };
    let (id, path, progress) = state
        .handover
        .start(&kind, user.user.id)
        .map_err(|e| match e {
            StartError::Busy => ApiError::new(
                StatusCode::CONFLICT,
                "busy",
                "another slim edition, binder or bundle is being made; try again when it is done",
            )
            .with_retry_after(std::time::Duration::from_secs(5)),
            StartError::Io(e) => ApiError::internal(format!("cannot start the job: {e}")),
        })?;
    // Frees the slot if planning fails (or the request goes away).
    let slot = state.handover.guard(&id);
    let readable = user.spaces.readable();
    let work_dir = state.handover.dir().to_owned();
    let (plan, slot) = db(&state, move |conn| {
        let plan = slim::plan(conn, device_id, &readable, &opts)?;
        // Pinned pages first: the staging PDF and the slim edition are both
        // on disk before the staging file is removed, each at most about
        // the size of the imported sources.
        require_space(
            &work_dir,
            plan.source_bytes()
                .saturating_mul(2)
                .saturating_add(SPACE_MARGIN),
            "this slim edition",
            available_space,
        )?;
        Ok((plan, slot))
    })
    .await?;
    let jobs = state.handover.clone();
    let ingest = state.ingest.clone();
    let job_id = id.clone();
    slot.disarm();
    if limited {
        state.handover.slim_started(user.user.id, Instant::now());
    }
    tokio::spawn(async move {
        let result =
            tokio::task::spawn_blocking(move || slim::run(plan, &ingest, &path, &progress)).await;
        let outcome = match result {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => {
                tracing::error!("slim edition failed: {e}");
                Err(format!("the slim edition could not be made: {e}"))
            }
            Err(e) => {
                tracing::error!("slim edition crashed: {e}");
                Err("the slim edition could not be made".to_owned())
            }
        };
        jobs.finish(&job_id, outcome);
    });
    tracing::info!(by = %user.user.username, device = device_id, "slim edition started");
    let status = state
        .handover
        .status(&id, user.user.id, true)
        .ok_or_else(|| ApiError::internal("job vanished"))?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

fn job_id(id: &str) -> Result<&str, ApiError> {
    if id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(id)
    } else {
        Err(gone())
    }
}

fn gone() -> ApiError {
    ApiError::not_found("no such slim edition (files expire after an hour)")
}

/// The status of the caller's slim job `id` (only slim jobs).
fn own_status(state: &AppState, user: &ReaderUser, id: &str) -> Result<JobStatus, ApiError> {
    let id = job_id(id)?;
    state
        .handover
        .status(id, user.user.id, user.user.role == Role::Admin)
        .filter(|s| s.kind == "slim")
        .ok_or_else(gone)
}

/// `GET /api/slim/{id}`: progress and, when done, the page map.
pub async fn status(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<JobStatus>, ApiError> {
    own_status(&state, &user, &id).map(Json)
}

/// `GET /api/slim/{id}/file`: the finished PDF as an attachment.
pub async fn file(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Response, ApiError> {
    let status = own_status(&state, &user, &id)?;
    let (path, out) = state
        .handover
        .file(&status.id, user.user.id, user.user.role == Role::Admin)
        .ok_or_else(gone)?;
    let file = tokio::fs::File::open(&path).await.map_err(|_| gone())?;
    let len = file.metadata().await.map_err(ApiError::internal)?.len();
    let mut res = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(file)));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(out.content_type),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(v) = disposition("attachment", &out.filename) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}
