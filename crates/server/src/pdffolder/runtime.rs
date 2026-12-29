//! Keeps the local folder and the WebDAV server up to date in the
//! background: each is looked at every [`POLL`], and a run starts when the
//! plan changed, once a day to look at every file, and when an admin asks.
//! A failed run is tried again after a growing pause.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use manualhive_core::Config;
use manualhive_db::import_sources::{self, WATCH};
use manualhive_db::integrations::{self, WEBDAV_PASSWORD};
use manualhive_db::outbound::{self, WEBDAV_SYNC};
use manualhive_db::{Database, settings};
use serde::{Deserialize, Serialize};

use super::local::Local;
use super::remote::Remote;
use super::sync::{self, Error, Options, Pause, Report};
use super::{Plan, Settings};
use crate::ownership::Catalog;
use crate::sources::watch;

const POLL: Duration = Duration::from_secs(15);
/// Every file is looked at this often, not only the list.
const VERIFY_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Pause after a failed run, doubled up to the longest.
const RETRY_FIRST: Duration = Duration::from_secs(5 * 60);
const RETRY_LONGEST: Duration = Duration::from_secs(60 * 60);

/// Where the folder is copied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    /// The local folder.
    Folder,
    /// The WebDAV server.
    Webdav,
}

impl TargetKind {
    const ALL: [TargetKind; 2] = [TargetKind::Folder, TargetKind::Webdav];

    /// Settings key: the place (path or address) written to before. When
    /// its list is gone, something is wrong ([`Pause::ListMissing`]).
    fn started_key(self) -> &'static str {
        match self {
            TargetKind::Folder => "pdf_folder_started",
            TargetKind::Webdav => "pdf_folder_webdav_started",
        }
    }

    /// The configured place, if any.
    pub fn place(self, s: &Settings) -> Option<&str> {
        match self {
            TargetKind::Folder => s.folder.as_deref(),
            TargetKind::Webdav => s.remote_url.as_deref(),
        }
    }
}

/// How the last run went, as the settings page shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    pub running: bool,
    /// When the last run ended (ms since epoch; empty after a restart until
    /// the first run).
    pub last_run_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub error: Option<String>,
    /// The run waits for a confirmation; `error` says why.
    pub needs_confirmation: Option<Pause>,
    pub report: Option<Report>,
}

#[derive(Debug, Default)]
struct Slot {
    status: Status,
    /// The place and plan of the last good run.
    done: Option<(String, [u8; 32])>,
    verified: Option<Instant>,
    retry: Option<(Instant, Duration)>,
    /// An admin asked for a run; `true`: and confirmed a pause.
    asked: Option<bool>,
}

/// The copies' upkeep. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PdfFolder {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: Config,
    db: Database,
    slots: [Mutex<Slot>; 2],
    /// One run per target at a time.
    gates: [tokio::sync::Mutex<()>; 2],
    wakes: [tokio::sync::Notify; 2],
    started: AtomicBool,
}

struct Setup {
    settings: Settings,
    plan: Plan,
    library: String,
    started: bool,
    /// Why the folder cannot be used where it is.
    misplaced: Option<String>,
    password: Option<String>,
    switched_on: bool,
}

impl PdfFolder {
    pub fn new(config: Config, db: Database) -> Self {
        PdfFolder {
            inner: Arc::new(Inner {
                config,
                db,
                slots: Default::default(),
                gates: Default::default(),
                wakes: Default::default(),
                started: AtomicBool::new(false),
            }),
        }
    }

    fn slot(&self, kind: TargetKind) -> MutexGuard<'_, Slot> {
        self.inner.slots[kind as usize]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self, kind: TargetKind) -> Status {
        self.slot(kind).status.clone()
    }

    /// Asks for a run that looks at every file; `confirmed` goes on past a
    /// [`Pause`].
    pub fn request(&self, kind: TargetKind, confirmed: bool) {
        self.slot(kind).asked = Some(confirmed);
        self.inner.wakes[kind as usize].notify_one();
    }

    /// The settings changed: old outcomes no longer count.
    pub fn settings_changed(&self, kind: TargetKind) {
        *self.slot(kind) = Slot {
            asked: Some(false),
            ..Slot::default()
        };
        self.inner.wakes[kind as usize].notify_one();
    }

    /// Starts the background task (once).
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        // One task each: a slow server does not hold up the folder.
        for kind in TargetKind::ALL {
            let this = self.clone();
            tokio::spawn(async move {
                loop {
                    this.tick(kind).await;
                    tokio::select! {
                        () = tokio::time::sleep(POLL) => {}
                        () = this.inner.wakes[kind as usize].notified() => {}
                    }
                }
            });
        }
    }

    fn setup(&self, kind: TargetKind) -> manualhive_db::Result<Option<Setup>> {
        let mut conn = self.inner.db.connect()?;
        let settings = super::load(&conn)?;
        let Some(place) = kind.place(&settings) else {
            return Ok(None);
        };
        let started = settings::get::<String>(&conn, kind.started_key())?.as_deref() == Some(place);
        let library = settings::instance_id(&conn)?;
        // Checked again before every run: the folder may lead elsewhere now.
        let misplaced = match kind {
            TargetKind::Folder if Path::new(place).is_dir() => {
                let watch = import_sources::list(&conn)?
                    .into_iter()
                    .find(|s| s.source == WATCH)
                    .map(|s| s.config)
                    .unwrap_or_default();
                let watch = watch::effective_dir(&self.inner.config, &watch).path;
                super::validate_folder(&self.inner.config, &watch, place).err()
            }
            _ => None,
        };
        let password = match kind {
            TargetKind::Folder => None,
            TargetKind::Webdav => integrations::secret(&conn, WEBDAV_PASSWORD)?,
        };
        let switched_on =
            kind == TargetKind::Folder || outbound::feature_enabled(&conn, WEBDAV_SYNC)?;
        let tx = conn.transaction()?;
        let catalog = Catalog::load(&tx)?;
        let plan = super::plan(
            &catalog,
            &self.inner.config.data_dir,
            settings.include_receipts,
        );
        Ok(Some(Setup {
            settings,
            plan,
            library,
            started,
            misplaced,
            password,
            switched_on,
        }))
    }

    /// Looks at one target and brings it up to date when it is due.
    pub async fn tick(&self, kind: TargetKind) {
        let _gate = self.inner.gates[kind as usize].lock().await;
        let this = self.clone();
        let setup = match tokio::task::spawn_blocking(move || this.setup(kind)).await {
            Ok(Ok(Some(s))) => s,
            Ok(Ok(None)) => {
                *self.slot(kind) = Slot::default();
                return;
            }
            Ok(Err(e)) => {
                tracing::warn!("cannot read the PDF folder's settings: {e}");
                return;
            }
            Err(e) => {
                tracing::warn!("PDF folder task failed: {e}");
                return;
            }
        };
        if !setup.switched_on {
            let mut slot = self.slot(kind);
            *slot = Slot::default();
            slot.status.error = Some(
                "switched off (Manage › Settings › Internet access: PDF folder on a WebDAV server)"
                    .into(),
            );
            return;
        }
        let place = kind.place(&setup.settings).unwrap_or("").to_owned();
        let now = (place.clone(), super::fingerprint(&setup.plan));
        let (verify, confirmed) = {
            let mut slot = self.slot(kind);
            let verify = slot.verified.is_none_or(|t| t.elapsed() >= VERIFY_EVERY);
            let waits = slot.retry.is_some_and(|(at, _)| Instant::now() < at);
            let due = !waits && (verify || slot.done.as_ref() != Some(&now));
            let asked = slot.asked.take();
            if asked.is_none() && !due {
                return;
            }
            slot.status.running = true;
            (verify || asked.is_some(), asked == Some(true))
        };
        let result = self.run(kind, &setup, &place, verify, confirmed).await;

        let mut slot = self.slot(kind);
        if !slot.status.running {
            // The settings changed meanwhile: this outcome is about the old
            // ones, and the next run is already asked for.
            return;
        }
        let at = manualhive_db::now_ms();
        slot.status.running = false;
        slot.status.last_run_at = Some(at);
        slot.status.needs_confirmation = None;
        match result {
            Ok(report) => {
                if report.written + report.removed + report.failed > 0 {
                    tracing::info!(
                        target_kind = ?kind, files = report.files, written = report.written,
                        removed = report.removed, failed = report.failed,
                        conflicts = report.conflicts, "PDF folder updated"
                    );
                }
                slot.status.error = None;
                slot.status.last_success_at = Some(at);
                if report.failed > 0 {
                    slot.done = None;
                    slot.retry = Some(back_off(slot.retry));
                } else {
                    slot.done = Some(now);
                    slot.retry = None;
                    if verify {
                        slot.verified = Some(Instant::now());
                    }
                }
                slot.status.report = Some(report);
            }
            Err(e) => {
                tracing::warn!(target_kind = ?kind, "cannot update the PDF folder: {e}");
                slot.status.error = Some(e.to_string());
                if let Error::Paused(why, _) = e {
                    slot.status.needs_confirmation = Some(why);
                }
                // Also while waiting: the share may be connected again.
                slot.retry = Some(back_off(slot.retry));
            }
        }
    }

    async fn run(
        &self,
        kind: TargetKind,
        setup: &Setup,
        place: &str,
        verify: bool,
        confirmed: bool,
    ) -> Result<Report, Error> {
        let opts = Options {
            library: &setup.library,
            started: setup.started,
            verify,
            confirmed,
        };
        let out = match kind {
            TargetKind::Folder => {
                if let Some(why) = &setup.misplaced {
                    return Err(Error::Stop(why.clone()));
                }
                let target = Local::open(Path::new(place))?;
                sync::run(&target, &setup.plan, opts).await?
            }
            TargetKind::Webdav => {
                let target = Remote::open(
                    self.inner.db.clone(),
                    place,
                    setup.settings.remote_username.as_deref(),
                    setup.password.clone(),
                )
                .await?;
                sync::run(&target, &setup.plan, opts).await?
            }
        };
        if !setup.started {
            let (db, place) = (self.inner.db.clone(), place.to_owned());
            tokio::task::spawn_blocking(move || {
                settings::set(&db.connect()?, kind.started_key(), &place)
            })
            .await
            .map_err(|e| Error::Stop(e.to_string()))?
            .map_err(|e| Error::Stop(e.to_string()))?;
        }
        Ok(out)
    }
}

fn back_off(last: Option<(Instant, Duration)>) -> (Instant, Duration) {
    let pause = last.map_or(RETRY_FIRST, |(_, p)| (p * 2).min(RETRY_LONGEST));
    (Instant::now() + pause, pause)
}
