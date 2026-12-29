//! Background upkeep of the mirror and the export, off the request path:
//! the mirror follows library changes (polled; a sync only runs when the
//! planned tree changed), the export runs on request (API, CLI) and on a
//! schedule (every `MANUALHIVE_EXPORT_HOURS`, default nightly).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use manualhive_db::Database;
use serde::Serialize;

use super::{export, mirror};

/// How often the mirror checks for library changes.
const MIRROR_POLL: Duration = Duration::from_secs(15);
/// How often the export schedule is checked.
const EXPORT_POLL: Duration = Duration::from_secs(10 * 60);
/// Delay before the first scheduled export check after start.
const EXPORT_FIRST_CHECK: Duration = Duration::from_secs(60);
/// How often expired backup downloads are removed.
const BACKUP_UPKEEP: Duration = Duration::from_secs(5 * 60);
/// Settings key holding the time (ms) of the last successful export.
pub const LAST_EXPORT_KEY: &str = "export.last_success_at";

/// State of the export, as `GET /api/export` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ExportStatus {
    pub running: bool,
    /// Whether exports include private annotations (the admin's choice,
    /// off by default).
    pub include_private_annotations: bool,
    pub last_started_at: Option<i64>,
    pub last_finished_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_report: Option<export::Report>,
}

/// Mirror and export upkeep for one data directory. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Ownership {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    data_dir: PathBuf,
    db: Database,
    /// Scheduled export interval (0: off).
    export_hours: u64,
    running: AtomicBool,
    status: Mutex<ExportStatus>,
    mirror_print: Mutex<Option<[u8; 32]>>,
    started: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Ownership {
    pub fn new(data_dir: PathBuf, db: Database, export_hours: u64) -> Self {
        Ownership {
            inner: Arc::new(Inner {
                data_dir,
                db,
                export_hours,
                running: AtomicBool::new(false),
                status: Mutex::new(ExportStatus::default()),
                mirror_print: Mutex::new(None),
                started: AtomicBool::new(false),
            }),
        }
    }

    /// The export status (the last success also survives restarts).
    pub fn status(&self) -> ExportStatus {
        let mut s = lock(&self.inner.status).clone();
        if s.last_success_at.is_none() {
            s.last_success_at = self.persisted_success();
        }
        s.running = self.inner.running.load(Ordering::SeqCst);
        s.include_private_annotations = self
            .inner
            .db
            .connect()
            .ok()
            .is_some_and(|c| export::includes_private(&c));
        s
    }

    fn persisted_success(&self) -> Option<i64> {
        let conn = self.inner.db.connect().ok()?;
        manualhive_db::settings::get::<i64>(&conn, LAST_EXPORT_KEY)
            .ok()
            .flatten()
    }

    /// Starts an export in the background unless one is running. Returns
    /// whether this call started it. Needs a Tokio runtime.
    pub fn request_export(&self) -> bool {
        if self
            .inner
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let worker = this.clone();
            let _ = tokio::task::spawn_blocking(move || worker.export_claimed()).await;
            this.inner.running.store(false, Ordering::SeqCst);
        });
        true
    }

    /// Runs an export now on this thread (the caller holds `running`).
    fn export_claimed(&self) {
        let started = manualhive_db::now_ms();
        lock(&self.inner.status).last_started_at = Some(started);
        let result = export::run(&self.inner.data_dir, &self.inner.db);
        let finished = manualhive_db::now_ms();
        let mut s = lock(&self.inner.status);
        s.last_finished_at = Some(finished);
        match result {
            Ok(report) => {
                tracing::info!(
                    devices = report.devices,
                    documents = report.documents,
                    pages = report.pages,
                    "export written"
                );
                s.last_success_at = Some(finished);
                s.last_error = None;
                s.last_report = Some(report);
                drop(s);
                match self.inner.db.connect() {
                    Ok(conn) => {
                        if let Err(e) =
                            manualhive_db::settings::set(&conn, LAST_EXPORT_KEY, &finished)
                        {
                            tracing::warn!("cannot record the export time: {e}");
                        }
                    }
                    Err(e) => tracing::warn!("cannot record the export time: {e}"),
                }
            }
            Err(e) => {
                tracing::error!("export failed: {e}");
                s.last_error = Some(e.to_string());
            }
        }
    }

    /// Brings the mirror up to date when the library changed since the last
    /// sync (blocking). Returns the report when a sync ran.
    pub fn mirror_if_changed(&self) -> std::io::Result<Option<mirror::Report>> {
        let data_dir = &self.inner.data_dir;
        // Lock first, then plan: a plan made before a CLI `manualhive mirror`
        // finished would be stale when applied.
        let _lock = super::lock_file(data_dir, "library")?;
        let catalog = mirror::load_catalog(&self.inner.db)?;
        let (plan, missing) = mirror::plan(&catalog, data_dir);
        let print = mirror::fingerprint(&plan);
        let root = data_dir.join(mirror::LIBRARY_DIR);
        if *lock(&self.inner.mirror_print) == Some(print) && root.is_dir() {
            return Ok(None);
        }
        let mut report = mirror::apply(&root, &plan)?;
        report.missing = missing;
        *lock(&self.inner.mirror_print) = Some(print);
        Ok(Some(report))
    }

    /// Starts the mirror and export-schedule tasks (once).
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut warned_copy = false;
            loop {
                let worker = this.clone();
                match tokio::task::spawn_blocking(move || worker.mirror_if_changed()).await {
                    Ok(Ok(Some(r))) => {
                        if r.written + r.removed > 0 {
                            tracing::info!(
                                files = r.files,
                                written = r.written,
                                removed = r.removed,
                                "library mirror updated"
                            );
                        }
                        if r.copied > 0 && !warned_copy {
                            warned_copy = true;
                            tracing::warn!(
                                copied = r.copied,
                                "the file system refused hard links; the library mirror \
                                 holds copies (uses extra space)"
                            );
                        }
                        if r.missing > 0 {
                            tracing::warn!(missing = r.missing, "stored files are missing");
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Ok(Err(e)) => tracing::warn!("cannot update the library mirror: {e}"),
                    Err(e) => tracing::warn!("library mirror task failed: {e}"),
                }
                tokio::time::sleep(MIRROR_POLL).await;
            }
        });
        // Expired backup downloads (a full copy of the store) do not wait
        // for someone to try downloading them.
        let backups = crate::api::ownership::backup_dir_in(&self.inner.data_dir);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(BACKUP_UPKEEP).await;
                let dir = backups.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::api::ownership::expire_backups(&dir)
                })
                .await
                {
                    Ok(Ok(0)) => {}
                    Ok(Ok(n)) => tracing::info!(removed = n, "expired backup downloads removed"),
                    Ok(Err(e)) => tracing::warn!("cannot remove expired backups: {e}"),
                    Err(e) => tracing::warn!("backup upkeep task failed: {e}"),
                }
            }
        });
        if self.inner.export_hours == 0 {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(EXPORT_FIRST_CHECK).await;
            loop {
                let check = this.clone();
                let due = tokio::task::spawn_blocking(move || check.export_due())
                    .await
                    .unwrap_or(false);
                if due && this.request_export() {
                    tracing::info!("scheduled export started");
                }
                tokio::time::sleep(EXPORT_POLL).await;
            }
        });
    }

    /// Whether the scheduled export should run (never run, the export is
    /// missing — e.g. a restored data directory — or the last success is
    /// older than the interval).
    pub fn export_due(&self) -> bool {
        let index = self
            .inner
            .data_dir
            .join(export::EXPORT_DIR)
            .join("index.html");
        if !index.is_file() {
            return true;
        }
        let interval =
            i64::try_from(self.inner.export_hours.saturating_mul(3_600_000)).unwrap_or(i64::MAX);
        match self.status().last_success_at {
            None => true,
            Some(t) => manualhive_db::now_ms().saturating_sub(t) >= interval,
        }
    }
}
