//! Print & handover: the house binder (a PDF with a cover, the
//! house essentials and one page per device), handover bundles (a ZIP per
//! location or device for selling the home or an item) and the continuity
//! kit (a one-page "if the admin isn't around" sheet).
//!
//! Generation is a background job ([`Jobs`]): `POST` starts it and answers
//! at once, the client polls its progress and, when it is done, fetches the
//! file by its unguessable id (the create-then-fetch pattern of backups). Files live in `data/tmp/handover/` for [`JOB_TTL`]; one job runs
//! at a time.
//!
//! Memory stays bounded on small hosts: the PDF is written page by page to
//! disk ([`manualhive_ingest::pdfwrite::PdfWriter`]), pinned pages are
//! rendered one at a time at a capped size
//! ([`manualhive_ingest::binder::EXCERPT_MAX_PX`]) and dropped once written,
//! and the ZIP is written entry by entry with files copied from the store
//! in small buffers.
//!
//! Nothing here reads credentials: no password hash, API token, session,
//! channel secret or integration key is ever loaded, so none can end up in
//! a file.

pub mod build;
pub mod redact;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long a finished file stays downloadable.
pub const JOB_TTL: Duration = Duration::from_secs(3600);
/// Finished jobs remembered at most (older ones and their files go first).
pub const MAX_JOBS: usize = 8;
/// Settings key of the print & handover settings (JSON object).
pub const SETTINGS_KEY: &str = "handover";
/// Longest household name.
pub const MAX_NAME_CHARS: usize = 100;
/// Longest free-text field.
pub const MAX_TEXT_CHARS: usize = 2000;
/// Slim editions a non-admin may start per hour: the job
/// slot is shared, so one reader must not keep it for themselves.
pub const SLIM_PER_HOUR: usize = 6;
/// The window of [`SLIM_PER_HOUR`].
pub const SLIM_WINDOW: Duration = Duration::from_secs(3600);

/// The admin-entered texts of the binder cover and the continuity kit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Printed on the cover ("The Millers' home").
    pub household_name: String,
    /// Where the printed binder is kept.
    pub binder_location: String,
    /// Where the offline copy (export, USB stick) is kept.
    pub offline_copy_location: String,
    /// Who to call (plumber, electrician, a neighbour with a key).
    pub contacts: String,
    /// How to reach the instance (beyond its address).
    pub access: String,
    /// Anything else for the continuity kit.
    pub notes: String,
}

impl Settings {
    /// Trims every field and checks the lengths.
    pub fn normalized(mut self) -> Result<Settings, String> {
        let fields: [(&str, &mut String, usize); 6] = [
            ("household_name", &mut self.household_name, MAX_NAME_CHARS),
            ("binder_location", &mut self.binder_location, MAX_TEXT_CHARS),
            (
                "offline_copy_location",
                &mut self.offline_copy_location,
                MAX_TEXT_CHARS,
            ),
            ("contacts", &mut self.contacts, MAX_TEXT_CHARS),
            ("access", &mut self.access, MAX_TEXT_CHARS),
            ("notes", &mut self.notes, MAX_TEXT_CHARS),
        ];
        for (name, value, max) in fields {
            let kept: String = value
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .collect();
            let trimmed = kept.trim().to_owned();
            if trimmed.chars().count() > max {
                return Err(format!("{name} is too long (at most {max} characters)"));
            }
            if name == "household_name" && trimmed.contains('\n') {
                return Err("household_name must be one line".into());
            }
            *value = trimmed;
        }
        Ok(self)
    }

    /// The household name for print ("Our home" when unset).
    pub fn household(&self) -> &str {
        let n = self.household_name.trim();
        if n.is_empty() { "Our home" } else { n }
    }
}

/// What a bundle covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "id")]
pub enum Scope {
    Location(i64),
    Device(i64),
}

/// What a job makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Binder {
        redact: bool,
        /// Add each device's cheat sheet page after its page.
        cheat_sheets: bool,
    },
    Bundle {
        scope: Scope,
        redact: bool,
        include_receipts: bool,
    },
    Continuity,
    /// A device's slim edition ([`crate::slim`]): shares the single
    /// job slot, so it never runs next to a binder or bundle (PDFium and
    /// memory stay bounded).
    Slim {
        device_id: i64,
    },
}

impl Kind {
    /// Whether the job leaves out prices and receipts.
    pub fn redacts(&self) -> bool {
        matches!(
            self,
            Kind::Binder { redact: true, .. } | Kind::Bundle { redact: true, .. }
        )
    }

    pub fn name(&self) -> &'static str {
        match self {
            Kind::Binder { .. } => "binder",
            Kind::Bundle { .. } => "bundle",
            Kind::Continuity => "continuity",
            Kind::Slim { .. } => "slim",
        }
    }
}

/// Where a job's progress is reported (shared with the worker thread).
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicUsize,
    total: AtomicUsize,
}

impl Progress {
    pub fn set_total(&self, total: usize) {
        self.total.store(total, Ordering::SeqCst);
    }
    pub fn step(&self) {
        self.done.fetch_add(1, Ordering::SeqCst);
    }
    pub fn done(&self) -> usize {
        self.done.load(Ordering::SeqCst)
    }
    pub fn total(&self) -> usize {
        self.total.load(Ordering::SeqCst)
    }
}

/// A finished file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub filename: String,
    pub content_type: &'static str,
    pub bytes: u64,
    /// Data about the file for the client (the slim edition's page map).
    pub result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Running,
    Done(Output),
    Failed(String),
}

#[derive(Debug)]
struct Job {
    kind: &'static str,
    user_id: i64,
    created_at: i64,
    created: Instant,
    progress: Arc<Progress>,
    state: State,
    path: PathBuf,
}

/// A job as the API reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobStatus {
    pub id: String,
    pub kind: &'static str,
    /// `running`, `done` or `failed`.
    pub state: &'static str,
    pub done: usize,
    pub total: usize,
    pub created_at: i64,
    pub filename: Option<String>,
    pub bytes: Option<u64>,
    pub error: Option<String>,
    /// What the finished job made, as data (slim editions: the page map,
    /// see [`crate::slim::SlimResult`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

/// Why a job cannot start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// Another job is running.
    Busy,
    Io(String),
}

/// The running and recent jobs. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Jobs {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    running: AtomicBool,
    jobs: Mutex<HashMap<String, Job>>,
    /// When each non-admin started their recent slim editions.
    slim_starts: Mutex<HashMap<i64, std::collections::VecDeque<Instant>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The job directory of a data directory.
pub fn dir_in(data_dir: &Path) -> PathBuf {
    data_dir
        .join(manualhive_core::config::TMP_DIR)
        .join("handover")
}

impl Jobs {
    /// Jobs writing into `dir` (see [`dir_in`]). Files left there by an
    /// earlier run are removed at startup ([`clean_leftovers`]).
    pub fn new(dir: PathBuf) -> Self {
        Jobs {
            inner: Arc::new(Inner {
                dir,
                running: AtomicBool::new(false),
                jobs: Mutex::new(HashMap::new()),
                slim_starts: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// Claims the single job slot and registers a job; the caller runs the
    /// work and reports with [`finish`](Self::finish). Returns the id, the
    /// output path (without extension handling: the caller writes there)
    /// and the progress handle.
    pub fn start(
        &self,
        kind: &Kind,
        user_id: i64,
    ) -> Result<(String, PathBuf, Arc<Progress>), StartError> {
        if self
            .inner
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(StartError::Busy);
        }
        let prepared = (|| {
            self.expire();
            std::fs::create_dir_all(&self.inner.dir)?;
            Ok::<_, std::io::Error>(())
        })();
        if let Err(e) = prepared {
            self.inner.running.store(false, Ordering::SeqCst);
            return Err(StartError::Io(e.to_string()));
        }
        let id = crate::auth::random_hex(16);
        let path = self.inner.dir.join(format!("{id}.out"));
        let progress = Arc::new(Progress::default());
        let mut jobs = lock(&self.inner.jobs);
        jobs.insert(
            id.clone(),
            Job {
                kind: kind.name(),
                user_id,
                created_at: manualhive_db::now_ms(),
                created: Instant::now(),
                progress: progress.clone(),
                state: State::Running,
                path: path.clone(),
            },
        );
        // Keep the newest few.
        while jobs.len() > MAX_JOBS {
            let oldest = jobs
                .iter()
                .filter(|(_, j)| j.state != State::Running)
                .min_by_key(|(_, j)| j.created)
                .map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            if let Some(j) = jobs.remove(&k) {
                let _ = std::fs::remove_file(&j.path);
            }
        }
        Ok((id, path, progress))
    }

    /// Forgets a job that never ran (its preparation failed) and frees the
    /// slot.
    pub fn abandon(&self, id: &str) {
        if let Some(j) = lock(&self.inner.jobs).remove(id) {
            let _ = std::fs::remove_file(&j.path);
        }
        self.inner.running.store(false, Ordering::SeqCst);
    }

    /// A guard that [abandons](Self::abandon) job `id` when dropped, unless
    /// it is [disarmed](SlotGuard::disarm) once the job's worker owns it.
    pub fn guard(&self, id: &str) -> SlotGuard {
        SlotGuard {
            jobs: self.clone(),
            id: Some(id.to_owned()),
        }
    }

    /// Whether user `user_id` may start another slim edition at `now`
    /// ([`SLIM_PER_HOUR`] in [`SLIM_WINDOW`]); `Err` holds how long until
    /// the oldest start leaves the window. Checks only; a start that
    /// really happens is recorded with [`slim_started`](Self::slim_started).
    pub fn slim_allowed(&self, user_id: i64, now: Instant) -> Result<(), Duration> {
        let mut starts = lock(&self.inner.slim_starts);
        // Forget what left the window (for every user: bounded memory).
        starts.retain(|_, times| {
            while times
                .front()
                .is_some_and(|t| now.saturating_duration_since(*t) >= SLIM_WINDOW)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
        match starts.get(&user_id) {
            Some(times) if times.len() >= SLIM_PER_HOUR => {
                let oldest = times.front().copied().unwrap_or(now);
                Err(SLIM_WINDOW.saturating_sub(now.saturating_duration_since(oldest)))
            }
            _ => Ok(()),
        }
    }

    /// Counts a slim edition that user `user_id` started at `now`.
    pub fn slim_started(&self, user_id: i64, now: Instant) {
        lock(&self.inner.slim_starts)
            .entry(user_id)
            .or_default()
            .push_back(now);
    }

    /// Records the outcome of a job and frees the slot.
    pub fn finish(&self, id: &str, result: Result<Output, String>) {
        {
            let mut jobs = lock(&self.inner.jobs);
            if let Some(j) = jobs.get_mut(id) {
                j.state = match result {
                    Ok(out) => State::Done(out),
                    Err(e) => {
                        let _ = std::fs::remove_file(&j.path);
                        State::Failed(e)
                    }
                };
            }
        }
        self.inner.running.store(false, Ordering::SeqCst);
    }

    /// A job's status, for its owner (or an admin).
    pub fn status(&self, id: &str, user_id: i64, admin: bool) -> Option<JobStatus> {
        let jobs = lock(&self.inner.jobs);
        let j = jobs.get(id)?;
        if j.user_id != user_id && !admin {
            return None;
        }
        if j.created.elapsed() > JOB_TTL && j.state != State::Running {
            return None;
        }
        let (state, filename, bytes, error, result) = match &j.state {
            State::Running => ("running", None, None, None, None),
            State::Done(o) => (
                "done",
                Some(o.filename.clone()),
                Some(o.bytes),
                None,
                o.result.clone(),
            ),
            State::Failed(e) => ("failed", None, None, Some(e.clone()), None),
        };
        Some(JobStatus {
            id: id.to_owned(),
            kind: j.kind,
            state,
            done: j.progress.done(),
            total: j.progress.total(),
            created_at: j.created_at,
            filename,
            bytes,
            error,
            result,
        })
    }

    /// The finished file of a job (path and output), for its owner (or an
    /// admin).
    pub fn file(&self, id: &str, user_id: i64, admin: bool) -> Option<(PathBuf, Output)> {
        let jobs = lock(&self.inner.jobs);
        let j = jobs.get(id)?;
        if (j.user_id != user_id && !admin) || j.created.elapsed() > JOB_TTL {
            return None;
        }
        match &j.state {
            State::Done(o) => Some((j.path.clone(), o.clone())),
            _ => None,
        }
    }

    /// Removes expired files every few minutes (a binder or bundle can be
    /// large; it should not wait for the next job). Needs a Tokio runtime.
    pub fn start_upkeep(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5 * 60)).await;
                let n = this.expire();
                if n > 0 {
                    tracing::info!(removed = n, "expired print & handover files removed");
                }
            }
        });
    }

    /// Forgets finished jobs older than [`JOB_TTL`] and removes their files.
    /// Returns how many were removed.
    pub fn expire(&self) -> usize {
        let mut jobs = lock(&self.inner.jobs);
        let old: Vec<String> = jobs
            .iter()
            .filter(|(_, j)| j.state != State::Running && j.created.elapsed() > JOB_TTL)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &old {
            if let Some(j) = jobs.remove(k) {
                let _ = std::fs::remove_file(&j.path);
            }
        }
        old.len()
    }
}

/// Frees the job slot when dropped (see [`Jobs::guard`]): a request that
/// fails or is cancelled while the job is being prepared cannot keep the
/// single slot taken.
#[derive(Debug)]
#[must_use = "dropping the guard abandons the job"]
pub struct SlotGuard {
    jobs: Jobs,
    id: Option<String>,
}

impl SlotGuard {
    /// The job's worker owns it now (it calls [`Jobs::finish`]).
    pub fn disarm(mut self) {
        self.id = None;
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.jobs.abandon(&id);
        }
    }
}

/// Removes the job directory with whatever an earlier run of the server
/// left in it (called at startup, before any job can start).
pub fn clean_leftovers(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slim_starts_are_limited_per_user_per_hour() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(dir.path().join("handover"));
        let t0 = Instant::now();
        for i in 0..SLIM_PER_HOUR {
            let at = t0 + Duration::from_secs(60 * i as u64);
            assert_eq!(jobs.slim_allowed(7, at), Ok(()));
            jobs.slim_started(7, at);
        }
        let later = t0 + Duration::from_secs(600);
        assert_eq!(
            jobs.slim_allowed(7, later),
            Err(SLIM_WINDOW - Duration::from_secs(600))
        );
        // Others are not affected; checking alone counts nothing.
        for _ in 0..10 {
            assert_eq!(jobs.slim_allowed(8, later), Ok(()));
        }
        // Once the oldest start leaves the window, one more is allowed.
        assert_eq!(jobs.slim_allowed(7, t0 + SLIM_WINDOW), Ok(()));
        // Old entries are forgotten (bounded memory).
        jobs.slim_allowed(1, t0 + 3 * SLIM_WINDOW).unwrap();
        assert!(lock(&jobs.inner.slim_starts).is_empty());
    }

    #[test]
    fn leftovers_of_an_earlier_run_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let jobs_dir = dir.path().join("handover");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::write(jobs_dir.join("0123.out"), b"old").unwrap();
        clean_leftovers(&jobs_dir).unwrap();
        assert!(!jobs_dir.exists());
        // A missing directory is fine.
        clean_leftovers(&jobs_dir).unwrap();
    }

    #[test]
    fn one_job_at_a_time_and_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(dir.path().join("handover"));
        let (id, path, progress) = jobs.start(&Kind::Continuity, 7).unwrap();
        assert_eq!(
            jobs.start(&Kind::Continuity, 7).err(),
            Some(StartError::Busy)
        );
        progress.set_total(3);
        progress.step();
        let s = jobs.status(&id, 7, false).unwrap();
        assert_eq!((s.state, s.done, s.total), ("running", 1, 3));
        assert!(jobs.status(&id, 8, false).is_none(), "other users");
        assert!(jobs.status(&id, 8, true).is_some(), "admins");
        assert!(jobs.file(&id, 7, false).is_none(), "not done yet");
        std::fs::write(&path, b"%PDF").unwrap();
        jobs.finish(
            &id,
            Ok(Output {
                filename: "kit.pdf".into(),
                content_type: "application/pdf",
                bytes: 4,
                result: None,
            }),
        );
        assert_eq!(jobs.status(&id, 7, false).unwrap().state, "done");
        assert_eq!(jobs.file(&id, 7, false).unwrap().0, path);
        // The slot is free again; a failure removes its file.
        let (id2, path2, _) = jobs.start(&Kind::Continuity, 7).unwrap();
        std::fs::write(&path2, b"partial").unwrap();
        jobs.finish(&id2, Err("boom".into()));
        assert!(!path2.exists());
        let s = jobs.status(&id2, 7, false).unwrap();
        assert_eq!((s.state, s.error.as_deref()), ("failed", Some("boom")));
        assert!(path.exists(), "the earlier file stays");
    }

    #[test]
    fn a_dropped_guard_frees_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(dir.path().join("handover"));
        let (id, _, _) = jobs.start(&Kind::Continuity, 7).unwrap();
        let guard = jobs.guard(&id);
        assert_eq!(
            jobs.start(&Kind::Continuity, 7).err(),
            Some(StartError::Busy)
        );
        drop(guard);
        assert!(jobs.status(&id, 7, false).is_none(), "forgotten");
        // Disarmed, the job keeps the slot until it finishes.
        let (id, _, _) = jobs.start(&Kind::Continuity, 7).unwrap();
        jobs.guard(&id).disarm();
        assert_eq!(
            jobs.start(&Kind::Continuity, 7).err(),
            Some(StartError::Busy)
        );
        jobs.finish(&id, Err("x".into()));
        assert!(jobs.start(&Kind::Continuity, 7).is_ok());
    }

    #[test]
    fn settings_are_trimmed_and_capped() {
        let s = Settings {
            household_name: "  The Millers \u{7} ".into(),
            contacts: " Jo\nAnn ".into(),
            ..Settings::default()
        }
        .normalized()
        .unwrap();
        assert_eq!(s.household_name, "The Millers");
        assert_eq!(s.contacts, "Jo\nAnn");
        assert!(
            Settings {
                notes: "x".repeat(MAX_TEXT_CHARS + 1),
                ..Settings::default()
            }
            .normalized()
            .is_err()
        );
        assert!(
            Settings {
                household_name: "a\nb".into(),
                ..Settings::default()
            }
            .normalized()
            .is_err()
        );
        assert_eq!(Settings::default().household(), "Our home");
    }
}
