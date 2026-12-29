//! Open-anywhere export (admins): start one and read its status. The export
//! itself runs in the background (see [`crate::ownership::Ownership`]).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::AppState;
use crate::auth::AdminUser;
use crate::ownership::ExportStatus;

#[derive(Debug, Serialize)]
pub struct ExportStarted {
    /// `false` when an export was already running (no second one starts).
    pub started: bool,
    #[serde(flatten)]
    pub status: ExportStatus,
}

async fn status_of(state: &AppState) -> Result<ExportStatus, ApiError> {
    let ownership = state.ownership.clone();
    tokio::task::spawn_blocking(move || ownership.status())
        .await
        .map_err(|e| ApiError::internal(format!("status task failed: {e}")))
}

/// `GET /api/export`
pub async fn status(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<ExportStatus>, ApiError> {
    Ok(Json(status_of(&state).await?))
}

/// Optional body of `POST /api/export`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportOptions {
    /// Include private annotations in this and later exports (saved; off
    /// by default). Absent: keep the saved choice.
    #[serde(default)]
    pub include_private_annotations: Option<bool>,
}

/// `POST /api/export` (optional body [`ExportOptions`]): 202, the export
/// runs in the background.
pub async fn start(
    user: AdminUser,
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<ExportStarted>), ApiError> {
    let options: ExportOptions = if body.iter().all(u8::is_ascii_whitespace) {
        ExportOptions::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    if let Some(include) = options.include_private_annotations {
        super::db(&state, move |conn| {
            Ok(manualhive_db::settings::set(
                conn,
                crate::ownership::export::INCLUDE_PRIVATE_KEY,
                &include,
            )?)
        })
        .await?;
        tracing::info!(by = %user.user.username, include, "export: private annotations choice");
    }
    let started = state.ownership.request_export();
    let status = status_of(&state).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ExportStarted { started, status }),
    ))
}

/// Where `POST /api/backup` writes its ZIP (inside the data directory's
/// temporary directory, so on the same disk as the data).
pub fn backup_download_dir(config: &manualhive_core::Config) -> std::path::PathBuf {
    backup_dir_in(&config.data_dir)
}

/// [`backup_download_dir`] for a data directory.
pub fn backup_dir_in(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir
        .join(manualhive_core::config::TMP_DIR)
        .join("backup")
}

/// How long a created backup stays downloadable.
pub const BACKUP_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

/// Removes everything in the backup download directory (startup; before a
/// new backup).
pub fn clean_backups(dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes backups older than [`BACKUP_TTL`] from `dir` (periodic upkeep;
/// the download also refuses them). Returns how many were removed.
pub fn expire_backups(dir: &std::path::Path) -> std::io::Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "zip") {
            continue;
        }
        let age = entry
            .metadata()?
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .unwrap_or_default();
        if age > BACKUP_TTL {
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(removed)
}

/// Space kept free beyond the estimated backup size.
const BACKUP_SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// Refuses (507) to start a backup that would not fit next to the data:
/// the ZIP holds the database and every stored original (deflate gains
/// little on PDFs), so their size plus a margin must be free.
fn check_backup_space(
    data_dir: &std::path::Path,
    out_dir: &std::path::Path,
) -> Result<(), ApiError> {
    check_backup_space_with(data_dir, out_dir, crate::ownership::backup::available_space)
}

fn check_backup_space_with(
    data_dir: &std::path::Path,
    out_dir: &std::path::Path,
    free_space: fn(&std::path::Path) -> Option<u64>,
) -> Result<(), ApiError> {
    let needed = crate::ownership::backup::estimated_size(data_dir)
        .map_err(ApiError::internal)?
        .saturating_add(BACKUP_SPACE_MARGIN);
    // The output directory may not exist yet: ask about its parent.
    let probe = out_dir.ancestors().find(|p| p.exists()).unwrap_or(data_dir);
    require_space(probe, needed, "a backup", free_space)
}

/// 507 `no_space` when the file system holding `probe` has less than
/// `needed` bytes free (unknown free space passes). Also used by print &
/// handover bundles.
pub(crate) fn require_space(
    probe: &std::path::Path,
    needed: u64,
    what: &str,
    free_space: fn(&std::path::Path) -> Option<u64>,
) -> Result<(), ApiError> {
    if let Some(available) = free_space(probe)
        && needed > available
    {
        return Err(ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "no_space",
            format!(
                "not enough free disk space for {what}: about {} MiB needed, {} MiB free",
                needed.div_ceil(1024 * 1024),
                available / (1024 * 1024)
            ),
        ));
    }
    Ok(())
}

/// Free space kept beyond a file's estimated size.
pub(crate) const SPACE_MARGIN: u64 = BACKUP_SPACE_MARGIN;

#[derive(Debug, Serialize)]
pub struct BackupCreated {
    /// Download with `GET /api/backup/{id}` (for [`BACKUP_TTL`]).
    pub id: String,
    pub filename: String,
    pub bytes: u64,
    pub manifest: crate::ownership::backup::Manifest,
}

fn backup_filename(created_at_ms: i64) -> String {
    let secs = u64::try_from(created_at_ms / 1000).unwrap_or(0);
    format!(
        "manualhive-backup-{}.zip",
        crate::ownership::backup::timestamp(secs)
    )
}

/// `POST /api/backup` (admins): writes a backup ZIP (database snapshot and
/// stored originals, as `manualhive backup`) for download. 201 with its id;
/// 409 while another backup is being written. Only the newest backup is
/// kept, for an hour. A POST (CSRF-checked) creates it; the download is a
/// plain GET of an unguessable id, so the browser streams it to disk.
pub async fn create_backup(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<BackupCreated>), ApiError> {
    let guard = state
        .backup_lock
        .clone()
        .try_lock_owned()
        .map_err(|_| ApiError::conflict("a backup is already being created"))?;
    let dir = backup_download_dir(&state.config);
    let data_dir = state.config.data_dir.clone();
    let (id, report) = tokio::task::spawn_blocking(move || {
        // The blocking task owns the lock: if the client goes away, the
        // request future is dropped but the ZIP is still being written, and
        // a retry must not clean the directory under it.
        let _guard = guard;
        clean_backups(&dir).map_err(ApiError::internal)?;
        check_backup_space(&data_dir, &dir)?;
        std::fs::create_dir_all(&dir).map_err(ApiError::internal)?;
        let id = crate::auth::random_hex(16);
        let report = crate::ownership::backup::create(&data_dir, &dir.join(format!("{id}.zip")))
            .map_err(|e| {
                let _ = clean_backups(&dir);
                ApiError::internal(format!("backup failed: {e}"))
            })?;
        Ok::<_, ApiError>((id, report))
    })
    .await
    .map_err(|e| ApiError::internal(format!("backup task failed: {e}")))??;
    tracing::info!(
        by = %user.user.username,
        bytes = report.bytes,
        documents = report.manifest.documents,
        "backup created for download"
    );
    Ok((
        StatusCode::CREATED,
        Json(BackupCreated {
            filename: backup_filename(report.manifest.created_at),
            id,
            bytes: report.bytes,
            manifest: report.manifest,
        }),
    ))
}

/// `GET /api/backup/{id}` (admins): streams the ZIP as an attachment.
pub async fn download_backup(
    _: AdminUser,
    State(state): State<AppState>,
    super::ApiPath(id): super::ApiPath<String>,
) -> Result<axum::response::Response, ApiError> {
    use axum::http::{HeaderValue, header};
    let gone = || ApiError::not_found("no such backup (they expire after an hour)");
    if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(gone());
    }
    let path = backup_download_dir(&state.config).join(format!("{id}.zip"));
    let file = tokio::fs::File::open(&path).await.map_err(|_| gone())?;
    let meta = file.metadata().await.map_err(ApiError::internal)?;
    let age = meta
        .modified()
        .ok()
        .and_then(|m| m.elapsed().ok())
        .unwrap_or_default();
    if age > BACKUP_TTL {
        drop(file);
        let _ = tokio::fs::remove_file(&path).await;
        return Err(gone());
    }
    let created_ms = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(file));
    let mut res = axum::response::Response::new(body);
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        backup_filename(created_ms)
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn old_backups_expire_in_upkeep() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(expire_backups(&dir.path().join("missing")).unwrap(), 0);
        let fresh = dir.path().join("a.zip");
        let old = dir.path().join("b.zip");
        let other = dir.path().join("c.txt");
        for p in [&fresh, &old, &other] {
            std::fs::write(p, b"zip").unwrap();
        }
        let past = SystemTime::now() - BACKUP_TTL - Duration::from_secs(60);
        for p in [&old, &other] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(past)
                .unwrap();
        }
        assert_eq!(expire_backups(dir.path()).unwrap(), 1);
        assert!(fresh.exists());
        assert!(!old.exists());
        assert!(other.exists(), "only backup ZIPs are touched");
    }

    #[test]
    fn backup_needs_room_for_the_store() {
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            data.path().join(manualhive_core::config::DB_FILE),
            vec![0; 1000],
        )
        .unwrap();
        let shard = data
            .path()
            .join(manualhive_core::config::STORE_DIR)
            .join("ab");
        std::fs::create_dir_all(&shard).unwrap();
        std::fs::write(shard.join("x"), vec![0; 5000]).unwrap();
        assert_eq!(
            crate::ownership::backup::estimated_size(data.path()).unwrap(),
            6000
        );
        let out = data.path().join("tmp").join("backup");
        let err = check_backup_space_with(data.path(), &out, |_| Some(1024 * 1024)).unwrap_err();
        assert_eq!(err.status, StatusCode::INSUFFICIENT_STORAGE);
        assert!(check_backup_space_with(data.path(), &out, |_| Some(1 << 40)).is_ok());
        assert!(check_backup_space_with(data.path(), &out, |_| None).is_ok());
    }
}
