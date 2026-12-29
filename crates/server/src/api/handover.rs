//! Print & handover: settings, and background jobs that make the
//! house binder, handover bundles and the continuity kit (see
//! [`crate::handover`]).
//!
//! Roles: editors make binders and bundles and may read the settings (the
//! household name is on every binder cover; the kit texts are meant for a
//! sheet on the wall, so they are not secret). Only admins change the
//! settings and print the continuity kit. A job's status
//! and file are visible to the user who started it (and to admins). The
//! file is fetched by a plain GET of the job's unguessable id once the job
//! is done (create-then-fetch pattern), so the browser streams it to
//! disk.

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use manualhive_core::Role;
use manualhive_db::{settings, users};
use serde::Deserialize;

use super::labels::{PUBLIC_BASE_URL, normalize_base_url};
use super::ownership::{SPACE_MARGIN, require_space};
use super::warranty::disposition;
use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{AdminUser, EditorUser};
use crate::handover::build::{self, BinderPlan, BundlePlan, Library};
use crate::handover::{
    JobStatus, Kind, Output, SETTINGS_KEY, Scope, Settings, SlotGuard, StartError,
};
use crate::ownership::backup::available_space;
use crate::ownership::names;

/// `GET /api/handover/settings` (editors and admins: see the module docs).
pub async fn get_settings(
    _: EditorUser,
    State(state): State<AppState>,
) -> Result<Json<Settings>, ApiError> {
    Ok(Json(
        db(&state, |conn| {
            Ok(settings::get::<Settings>(conn, SETTINGS_KEY)?.unwrap_or_default())
        })
        .await?,
    ))
}

/// `PUT /api/handover/settings` (admins): the household name and the
/// continuity kit's texts. Credentials do not belong here; nothing else is
/// read into the kit.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<Settings>,
) -> Result<Json<Settings>, ApiError> {
    let value = input.normalized().map_err(ApiError::bad_request)?;
    let saved = value.clone();
    db(&state, move |conn| {
        Ok(settings::set(conn, SETTINGS_KEY, &saved)?)
    })
    .await?;
    tracing::info!(by = %user.user.username, "print & handover settings changed");
    Ok(Json(value))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    /// `binder`, `bundle` or `continuity`.
    pub kind: String,
    /// Bundle of a location (with its sub-locations).
    #[serde(default)]
    pub location_id: Option<i64>,
    /// Bundle of one device.
    #[serde(default)]
    pub device_id: Option<i64>,
    /// Leave out every price and every receipt file.
    #[serde(default)]
    pub redact: bool,
    /// Bundles: add receipts and warranty cards (receipts never with
    /// `redact`).
    #[serde(default)]
    pub include_receipts: bool,
    /// Binder: add each device's cheat sheet (as readers see it) after its
    /// page.
    #[serde(default)]
    pub cheat_sheets: bool,
    /// Overrides the saved public base URL for the QR codes.
    #[serde(default)]
    pub base_url: Option<String>,
}

/// Everything a job needs, gathered before it starts.
struct Prepared {
    kind: Kind,
    library: Option<Library>,
    base: Option<String>,
    admins: Vec<String>,
    settings: Settings,
    today: String,
}

fn prepare(
    conn: &mut manualhive_db::rusqlite::Connection,
    kind: Kind,
    given_base: Option<String>,
    spaces: &[i64],
) -> Result<Prepared, ApiError> {
    let base = match given_base {
        Some(b) => Some(b),
        None => settings::get::<String>(conn, PUBLIC_BASE_URL)?,
    };
    if let Kind::Continuity = kind {
        let admins = users::list(conn)?
            .into_iter()
            .filter(|u| u.role == Role::Admin && !u.disabled)
            .map(|u| u.display_name.unwrap_or(u.username))
            .collect();
        return Ok(Prepared {
            kind,
            library: None,
            base,
            admins,
            settings: settings::get::<Settings>(conn, SETTINGS_KEY)?.unwrap_or_default(),
            today: manualhive_db::maintenance::today(conn)?,
        });
    }
    if base.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "no_public_url",
            "set the public address first (Manage → Settings) or pass base_url: the QR codes \
             need it",
        ));
    }
    let mut library = Library::load(conn, spaces)?;
    if let Kind::Binder {
        cheat_sheets: true, ..
    } = kind
    {
        library.load_cheat_sheets(conn)?;
    }
    // The one place a redacted job gets its data: every output is made
    // from this copy (see `handover::redact`).
    let library = if kind.redacts() {
        library.redacted()
    } else {
        library
    };
    if let Kind::Bundle { scope, .. } = kind {
        if library.scope_name(scope).is_none() {
            return Err(ApiError::not_found(match scope {
                Scope::Location(_) => "location not found",
                Scope::Device(_) => "device not found",
            }));
        }
        if library.scoped(scope).is_empty() {
            return Err(ApiError::bad_request(
                "there are no devices in this location",
            ));
        }
    }
    Ok(Prepared {
        kind,
        settings: library.settings.clone(),
        today: library.today.clone(),
        library: Some(library),
        base,
        admins: Vec::new(),
    })
}

/// 507 `no_space` when a binder or bundle would not fit into `work_dir`
/// (the bundle's stored files plus its binder, or the binder alone).
fn check_space(
    p: &Prepared,
    work_dir: &std::path::Path,
    free_space: fn(&std::path::Path) -> Option<u64>,
) -> Result<(), ApiError> {
    let needed = match (&p.kind, &p.library) {
        (
            Kind::Bundle {
                scope,
                include_receipts,
                ..
            },
            Some(lib),
        ) => Some((
            build::bundle_bytes(lib, *scope, *include_receipts),
            "this bundle",
        )),
        (Kind::Binder { .. }, Some(lib)) => Some((
            build::binder_bytes(lib, &lib.ordered_devices()),
            "this binder",
        )),
        _ => None,
    };
    match needed {
        Some((bytes, what)) => require_space(
            work_dir,
            bytes.saturating_add(SPACE_MARGIN),
            what,
            free_space,
        ),
        None => Ok(()),
    }
}

/// Runs a prepared job, writing to `path` (blocking).
fn run(
    p: Prepared,
    ingest: &manualhive_ingest::Ingest,
    store_dir: &std::path::Path,
    work_dir: &std::path::Path,
    path: &std::path::Path,
    progress: &crate::handover::Progress,
) -> std::io::Result<Output> {
    let household = names::segment(p.settings.household(), "Home", 60);
    let file = std::fs::File::create(path)?;
    let base = p.base.unwrap_or_default();
    if let Some(lib) = &p.library
        && p.kind.redacts() != lib.is_redacted()
    {
        return Err(std::io::Error::other(
            "redacted job without the redacted library",
        ));
    }
    let (filename, content_type) = match (&p.kind, &p.library) {
        (Kind::Continuity, _) => {
            progress.set_total(1);
            build::write_continuity(
                &p.settings,
                (!base.is_empty()).then_some(base.as_str()),
                p.admins,
                &p.today,
                std::io::BufWriter::new(file),
            )?;
            progress.step();
            (
                format!("If the admin isn't around - {household}.pdf"),
                "application/pdf",
            )
        }
        (Kind::Binder { .. }, Some(lib)) => {
            build::write_binder(
                lib,
                ingest,
                &base,
                &BinderPlan {
                    title: "House binder".into(),
                    devices: lib.ordered_devices(),
                    essentials: true,
                },
                std::io::BufWriter::new(file),
                progress,
                true,
            )?;
            (
                format!("House binder - {household} - {}.pdf", p.today),
                "application/pdf",
            )
        }
        (
            Kind::Bundle {
                scope,
                include_receipts,
                ..
            },
            Some(lib),
        ) => {
            let scope_name = lib.scope_name(*scope).unwrap_or_default();
            build::write_bundle(
                lib,
                ingest,
                store_dir,
                work_dir,
                &BundlePlan {
                    base: &base,
                    scope: *scope,
                    scope_name: scope_name.clone(),
                    devices: lib.scoped(*scope),
                    include_receipts: *include_receipts,
                },
                file,
                progress,
            )?;
            (
                format!(
                    "Handover - {} - {}.zip",
                    names::segment(&scope_name, "Home", 60),
                    p.today
                ),
                "application/zip",
            )
        }
        _ => return Err(std::io::Error::other("job without its library")),
    };
    let bytes = std::fs::metadata(path)?.len();
    Ok(Output {
        filename,
        content_type,
        bytes,
        result: None,
    })
}

/// `POST /api/handover/jobs`: starts a binder, bundle or continuity-kit
/// job; 202 with its status. 409 while another job runs.
pub async fn start_job(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<JobRequest>,
) -> Result<(StatusCode, Json<JobStatus>), ApiError> {
    let kind = match req.kind.as_str() {
        "binder" => Kind::Binder {
            redact: req.redact,
            cheat_sheets: req.cheat_sheets,
        },
        "bundle" => {
            let scope = match (req.location_id, req.device_id) {
                (Some(l), None) => Scope::Location(l),
                (None, Some(d)) => Scope::Device(d),
                _ => {
                    return Err(ApiError::bad_request(
                        "a bundle needs exactly one of location_id or device_id",
                    ));
                }
            };
            Kind::Bundle {
                scope,
                redact: req.redact,
                include_receipts: req.include_receipts,
            }
        }
        "continuity" => {
            if user.user.role != Role::Admin {
                return Err(ApiError::forbidden(
                    "only admins can print the continuity kit",
                ));
            }
            Kind::Continuity
        }
        _ => {
            return Err(ApiError::bad_request(
                "kind must be binder, bundle or continuity",
            ));
        }
    };
    if !matches!(kind, Kind::Bundle { .. })
        && (req.location_id.is_some() || req.device_id.is_some())
    {
        return Err(ApiError::bad_request(
            "location_id and device_id are for bundles only",
        ));
    }
    let given = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_base_url)
        .transpose()?;
    // The single slot is claimed before the library is read, so a busy
    // server answers 409 without loading anything.
    let (id, path, progress) = state
        .handover
        .start(&kind, user.user.id)
        .map_err(|e| match e {
            StartError::Busy => ApiError::new(
                StatusCode::CONFLICT,
                "busy",
                "another binder, bundle or kit is being made; try again when it is done",
            )
            .with_retry_after(std::time::Duration::from_secs(5)),
            StartError::Io(e) => ApiError::internal(format!("cannot start the job: {e}")),
        })?;
    // Until the job is handed to its worker, dropping this (an error while
    // the library is read) frees the slot. The guard lives inside the
    // database task: a client that goes away does not free the slot while
    // the library is still being read.
    let slot = state.handover.guard(&id);
    let work_dir = state.handover.dir().to_owned();
    // The binder holds the spaces the caller sees (the chosen one,
    // else all of theirs).
    let spaces = user.spaces.view();
    let (prepared, slot) = prepare_in_slot(&state, slot, move |conn| {
        let p = prepare(conn, kind, given, &spaces)?;
        check_space(&p, &work_dir, available_space)?;
        Ok(p)
    })
    .await?;
    let jobs = state.handover.clone();
    let ingest = state.ingest.clone();
    let store_dir = state.config.store_dir();
    let work_dir = jobs.dir().to_owned();
    let job_id = id.clone();
    let kind_name = prepared.kind.name();
    slot.disarm();
    tokio::spawn(async move {
        let worker_jobs = jobs.clone();
        let worker_id = job_id.clone();
        let result = tokio::task::spawn_blocking(move || {
            run(prepared, &ingest, &store_dir, &work_dir, &path, &progress)
        })
        .await;
        let outcome = match result {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => {
                tracing::error!(kind = kind_name, "print & handover job failed: {e}");
                Err(format!("the file could not be made: {e}"))
            }
            Err(e) => {
                tracing::error!(kind = kind_name, "print & handover job crashed: {e}");
                Err("the file could not be made".to_owned())
            }
        };
        worker_jobs.finish(&worker_id, outcome);
    });
    tracing::info!(by = %user.user.username, kind = kind_name, "print & handover job started");
    let status = state
        .handover
        .status(&id, user.user.id, true)
        .ok_or_else(|| ApiError::internal("job vanished"))?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

/// Runs `f` (reading the library) on a database thread that owns `slot`:
/// the slot stays claimed until `f` has finished even when the request is
/// cancelled meanwhile (the guard is dropped on that thread, or with the
/// unclaimed result), so cancelled requests cannot pile up library loads.
async fn prepare_in_slot<T, F>(
    state: &AppState,
    slot: SlotGuard,
    f: F,
) -> Result<(T, SlotGuard), ApiError>
where
    T: Send + 'static,
    F: FnOnce(&mut manualhive_db::rusqlite::Connection) -> Result<T, ApiError> + Send + 'static,
{
    db(state, move |conn| {
        let out = f(conn)?;
        Ok((out, slot))
    })
    .await
}

fn job_id(id: &str) -> Result<&str, ApiError> {
    if id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(id)
    } else {
        Err(gone())
    }
}

fn gone() -> ApiError {
    ApiError::not_found("no such job (files expire after an hour)")
}

/// `GET /api/handover/jobs/{id}`: progress and outcome.
pub async fn job_status(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<JobStatus>, ApiError> {
    let id = job_id(&id)?;
    state
        .handover
        .status(id, user.user.id, user.user.role == Role::Admin)
        .map(Json)
        .ok_or_else(gone)
}

/// `GET /api/handover/jobs/{id}/file`: the finished PDF or ZIP as an
/// attachment.
pub async fn job_file(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Response, ApiError> {
    let id = job_id(&id)?;
    let (path, out) = state
        .handover
        .file(id, user.user.id, user.user.role == Role::Admin)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(kind: Kind) -> Prepared {
        let dir = tempfile::tempdir().unwrap();
        let db = manualhive_db::Database::open_in_dir(dir.path()).unwrap();
        let mut conn = db.connect().unwrap();
        let device = manualhive_db::devices::create(
            &conn,
            manualhive_db::spaces::DEFAULT_SPACE_ID,
            &manualhive_db::devices::DeviceInput {
                name: "Boiler".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let kind = match kind {
            Kind::Bundle {
                redact,
                include_receipts,
                ..
            } => Kind::Bundle {
                scope: Scope::Device(device.id),
                redact,
                include_receipts,
            },
            k => k,
        };
        prepare(
            &mut conn,
            kind,
            Some("https://h.example".into()),
            &[manualhive_db::spaces::DEFAULT_SPACE_ID],
        )
        .unwrap()
    }

    #[test]
    fn binders_and_bundles_need_free_space() {
        fn none(_: &std::path::Path) -> Option<u64> {
            Some(0)
        }
        fn plenty(_: &std::path::Path) -> Option<u64> {
            Some(u64::MAX)
        }
        fn unknown(_: &std::path::Path) -> Option<u64> {
            None
        }
        let dir = tempfile::tempdir().unwrap();
        for kind in [
            Kind::Binder {
                redact: false,
                cheat_sheets: false,
            },
            Kind::Binder {
                redact: true,
                cheat_sheets: true,
            },
            Kind::Bundle {
                scope: Scope::Device(0),
                redact: false,
                include_receipts: true,
            },
        ] {
            let p = prepared(kind.clone());
            let err = check_space(&p, dir.path(), none).unwrap_err();
            assert_eq!(err.status, StatusCode::INSUFFICIENT_STORAGE, "{kind:?}");
            assert_eq!(err.code, "no_space");
            assert!(check_space(&p, dir.path(), plenty).is_ok());
            assert!(check_space(&p, dir.path(), unknown).is_ok());
        }
        // The kit is one page: no check.
        let p = prepared(Kind::Continuity);
        assert!(check_space(&p, dir.path(), none).is_ok());
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;

    /// A cancelled request must not free the job slot while its library
    /// read is still running: otherwise every retry would
    /// start another full library load.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_request_keeps_the_slot_until_prepare_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let config = manualhive_core::Config {
            data_dir: dir.path().to_owned(),
            ..manualhive_core::Config::default()
        };
        let db = manualhive_db::Database::open_in_dir(&config.data_dir).unwrap();
        let state = AppState::new(config, db).unwrap();
        let kind = Kind::Binder {
            redact: false,
            cheat_sheets: false,
        };
        let (id, _, _) = state.handover.start(&kind, 1).unwrap();
        let slot = state.handover.guard(&id);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let task_state = state.clone();
        let request = tokio::spawn(async move {
            prepare_in_slot(&task_state, slot, move |_conn| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                done_tx.send(()).unwrap();
                Ok(())
            })
            .await
            .map(|(_, slot)| slot.disarm())
        });
        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
            .await
            .unwrap();
        // The client goes away while the library is read.
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(
            matches!(state.handover.start(&kind, 1), Err(StartError::Busy)),
            "the slot is still held while prepare runs"
        );
        release_tx.send(()).unwrap();
        tokio::task::spawn_blocking(move || done_rx.recv().unwrap())
            .await
            .unwrap();
        // Once prepare is over, the abandoned job frees the slot.
        let mut freed = false;
        for _ in 0..200 {
            if state.handover.start(&kind, 1).is_ok() {
                freed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(freed, "the slot is freed after prepare finished");
    }
}
