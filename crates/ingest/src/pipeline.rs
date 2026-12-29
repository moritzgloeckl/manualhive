//! The ingest pipeline: a SQLite-persisted job queue processed by a bounded
//! pool of worker threads.
//!
//! # Stage model
//!
//! Every document goes through one document-level stage, [`Stage::Prepare`]
//! (wrap images into a PDF, count pages, read metadata and bookmarks), which
//! queues the first per-page stage for every page. Each per-page stage, when
//! done, queues the next one for its page ([`PAGE_STAGES`]). Workers take
//! batches of page jobs of one document and run them with one opened file;
//! the stage-specific work is a single function, `Ingest::run_page`. Results and the
//! follow-up job are written in one transaction with the job's completion, so
//! a crash at any point leaves either the old or the new state: after a
//! restart, interrupted jobs run again ([`Ingest::recover`]) and, as pages are
//! keyed by `(document, page_no)`, nothing is duplicated.
//!
//! A document is `ready` once it has no queued or running jobs left; it is
//! `failed` when its prepare stage failed for good. Pages that failed for good
//! are listed in the document's `error` but do not fail the document.
//!
//! Per-page stages: [`Stage::PageText`] (PDFium text layer, word boxes,
//! thumbnail), [`Stage::Ocr`] (only pages whose text layer is empty or
//! nearly so: render at 300 dpi under the PDFium lock, then run tesseract
//! outside it) and [`Stage::Analyze`] (language among the household
//! languages, error-code extraction). When a document's last job is done,
//! pages too short for detection inherit their neighbours' language
//! ([`lang::smooth`]). Later milestones add stages by extending [`Stage`],
//! [`PAGE_STAGES`] and `run_page`. Search indexing is not a stage: SQLite
//! triggers queue every page write for the search indexer
//! (`manualhive_search`), so pages become searchable once their text is
//! stored and are refreshed when Analyze adds language and codes.
//!
//! # The PDFium lock
//!
//! PDFium is used behind one global lock ([`pdf`]). A worker running a batch
//! of PDF pages keeps its document open between pages while nobody else
//! waits for the lock. When an interactive thread waits (an on-demand
//! thumbnail), it closes the file after the current page, lets the waiter in
//! and reopens the file for its next page; another waiting worker only gets
//! its turn every [`WORKER_YIELD_PAGES`] pages, so two workers do not reopen
//! their files on every page.
//!
//! # Attempts and stopping
//!
//! A job's attempt is counted when work on it starts — for PDF stages after
//! taking the global PDFium lock — not when it is claimed, so a crash only
//! charges the job that was being processed, never the rest of a claimed
//! batch. On [`Ingest::stop`] workers finish their current page and give the
//! jobs they have not started back to the queue; [`Ingest::shutdown`] also
//! waits for them.
//!
//! # Hostile input
//!
//! PDF and image work runs on the worker threads (never on the async
//! runtime), with panics caught per job: a panicking job is marked failed
//! with the panic message. Page counts, outline sizes, image and render sizes
//! are capped. A crash of the whole process (e.g. inside PDFium) counts as an
//! attempt of the job being processed, so a file that keeps crashing the server is failed after
//! `max_attempts` restarts instead of crash-looping.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use manualhive_core::DocStatus;
use manualhive_core::store::path_for;
use manualhive_db::code_cards::ExtractedCard;
use manualhive_db::documents::{self, Document};
use manualhive_db::jobs::{self, FailOutcome, Job, Progress};
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::{Database, now_ms};
use manualhive_db::{code_cards, nameplates, pages, settings};
use serde::Serialize;

use crate::IngestError;
use crate::codecards;
use crate::lang::{self, Languages};
use crate::ocr;
use crate::pdf::{self, Doc};

/// A pipeline stage; its [`kind`](Stage::kind) is stored in `jobs.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Document level: derive the PDF for images, page count, metadata,
    /// bookmarks; queues the first page stage for every page.
    Prepare,
    /// Per page: text, word boxes, page size, thumbnail.
    PageText,
    /// Per page: OCR when the text layer is empty or nearly so.
    Ocr,
    /// Per page: language detection and error-code extraction.
    Analyze,
}

/// Job kind of nameplate OCR: not a document stage; the job names
/// its draft (`jobs.nameplate_id`) and runs on the same worker pool, so it
/// shares the pool's bounded concurrency (`MANUALHIVE_INGEST_WORKERS`).
pub const NAMEPLATE_JOB: &str = "nameplate";

/// Per-page stages, in the order they run.
pub const PAGE_STAGES: &[Stage] = &[Stage::PageText, Stage::Ocr, Stage::Analyze];

impl Stage {
    pub const ALL: &'static [Stage] =
        &[Stage::Prepare, Stage::PageText, Stage::Ocr, Stage::Analyze];

    pub const fn kind(self) -> &'static str {
        match self {
            Stage::Prepare => "prepare",
            Stage::PageText => "page_text",
            Stage::Ocr => "ocr",
            Stage::Analyze => "analyze",
        }
    }

    pub fn from_kind(kind: &str) -> Option<Stage> {
        Stage::ALL.iter().copied().find(|s| s.kind() == kind)
    }

    /// Job priority: document-level work first, so new uploads get their
    /// page count (and first pages) quickly; slow OCR last.
    pub const fn priority(self) -> i64 {
        match self {
            Stage::Prepare => 10,
            Stage::PageText | Stage::Analyze => 0,
            Stage::Ocr => -1,
        }
    }

    /// Whether the stage works on the PDF opened for the whole batch (under
    /// the global PDFium lock, see the module docs).
    pub const fn needs_pdf(self) -> bool {
        match self {
            Stage::Prepare | Stage::PageText => true,
            Stage::Ocr | Stage::Analyze => false,
        }
    }

    /// Whether `run_page` counts the job's attempt itself (OCR: only once
    /// it holds the PDFium lock, so waiting for the lock is never charged).
    const fn starts_itself(self) -> bool {
        matches!(self, Stage::Ocr)
    }

    /// The per-page stage after this one, if any.
    pub fn next_page_stage(self) -> Option<Stage> {
        let i = PAGE_STAGES.iter().position(|s| *s == self)?;
        PAGE_STAGES.get(i + 1).copied()
    }
}

/// Stores the result of a per-page stage, inside the transaction that
/// completes its job (see [`Ingest::run_page`]).
type PageWrite = Box<dyn FnOnce(&Connection) -> Result<(), IngestError>>;

/// Pipeline settings.
#[derive(Debug, Clone)]
pub struct IngestConfig {
    /// Content-addressed originals (`<data>/store`).
    pub store_dir: PathBuf,
    /// Derived files that are not disposable, e.g. PDFs wrapped around
    /// uploaded images (`<data>/derived`).
    pub derived_dir: PathBuf,
    /// Disposable cache: thumbnails (`<data>/cache`).
    pub cache_dir: PathBuf,
    /// Worker threads (bounded concurrency).
    pub workers: usize,
    /// Most pages accepted per document.
    pub max_pages: usize,
    /// Most page jobs one worker takes at once (one opened file).
    pub batch: usize,
    /// Longest a tesseract run may take for one page; it is killed then.
    pub ocr_timeout: Duration,
}

impl IngestConfig {
    pub fn from_config(c: &manualhive_core::Config) -> Self {
        IngestConfig {
            store_dir: c.store_dir(),
            derived_dir: c.derived_dir(),
            cache_dir: c.cache_dir(),
            workers: c.ingest_workers,
            max_pages: c.max_pages,
            batch: 16,
            ocr_timeout: ocr::DEFAULT_TIMEOUT,
        }
    }
}

/// Thumbnail width in pixels (height follows the page, capped at 4×).
pub const THUMB_WIDTH: u32 = 320;
const THUMB_MAX_HEIGHT: u32 = THUMB_WIDTH * 4;

/// Processing status of a document (`GET /api/documents/{id}/status`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocumentStatus {
    pub document_id: i64,
    pub status: DocStatus,
    pub error: Option<String>,
    pub page_count: Option<i64>,
    /// Pages extracted so far.
    pub pages: i64,
    /// Jobs of the current processing run by state.
    pub jobs: Progress,
    /// The same by stage (`prepare`, `page_text`, `ocr`, `analyze`); page
    /// stages count one job per page, so `ocr` is OCR progress in pages.
    pub stages: std::collections::BTreeMap<String, Progress>,
    /// Whether the PDF engine is installed (without it nothing is processed).
    pub pdfium_available: bool,
    /// Whether tesseract is installed (without it scanned pages stay
    /// without text).
    pub ocr_available: bool,
}

/// The pipeline: owns the queue workers. Cheap to share via `Arc`.
#[derive(Debug)]
pub struct Ingest {
    db: Database,
    cfg: IngestConfig,
    /// Wake-up generation counter for idle workers.
    wake: Mutex<u64>,
    cond: Condvar,
    stop: AtomicBool,
    running_workers: AtomicUsize,
    handles: Mutex<Vec<JoinHandle<()>>>,
    /// Serialises writing a derived file or thumbnail of a stored file with
    /// removing them ([`Ingest::remove_derived`]), striped by SHA-256. A
    /// write that comes after the removal recreates the folder and is swept
    /// by the writer's own [`Ingest::sweep_if_unused`]; without the lock the
    /// removal could see the folder filled again between emptying and
    /// removing it, and fail with `DirectoryNotEmpty`.
    file_locks: [Mutex<()>; FILE_LOCK_STRIPES],
}

const FILE_LOCK_STRIPES: usize = 16;

/// Queues processing of a document (idempotent). Use inside the transaction
/// that creates the document, then call [`Ingest::notify`].
pub fn enqueue_document(conn: &Connection, document_id: i64) -> Result<bool, IngestError> {
    Ok(jobs::enqueue(
        conn,
        Stage::Prepare.kind(),
        Some(document_id),
        None,
        Stage::Prepare.priority(),
    )?)
}

/// Path of the PDF wrapped around an uploaded image.
pub fn derived_pdf_path(derived_dir: &Path, sha256: &str) -> Option<PathBuf> {
    path_for(derived_dir, sha256).map(|p| p.with_extension("pdf"))
}

/// Directory with the cached thumbnails of a stored file.
pub fn thumb_dir(cache_dir: &Path, sha256: &str) -> Option<PathBuf> {
    path_for(&cache_dir.join("thumbs"), sha256)
}

/// Path of a cached page thumbnail (PNG).
pub fn thumb_path(cache_dir: &Path, sha256: &str, page_no: i64) -> Option<PathBuf> {
    thumb_dir(cache_dir, sha256).map(|d| d.join(format!("{page_no}-w{THUMB_WIDTH}.png")))
}

/// Writes `bytes` to `dest` atomically (temporary file + rename).
fn write_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = dest
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent directory"))?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile_in(dir)?;
    std::io::Write::write_all(&mut tmp.1, bytes)?;
    tmp.1.sync_all()?;
    std::fs::rename(&tmp.0, dest)?;
    tmp.0 = PathBuf::new(); // renamed: nothing to clean up
    Ok(())
}

/// A uniquely named temporary file in `dir`, removed on drop unless renamed.
struct TempFile(PathBuf, std::fs::File);

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn tempfile_in(dir: &Path) -> std::io::Result<TempFile> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".tmp-{}-{}-{n}", std::process::id(), now_ms()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => return Ok(TempFile(path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Runs `f`, turning a panic into [`IngestError::Panic`].
fn guarded<T>(f: impl FnOnce() -> Result<T, IngestError>) -> Result<T, IngestError> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(IngestError::Panic(panic_message(p.as_ref()))),
    }
}

fn immediate<T>(
    conn: &mut Connection,
    f: impl FnOnce(&Connection) -> Result<T, IngestError>,
) -> Result<T, IngestError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Updates a document's status once it has no active jobs left.
fn finish_if_idle(conn: &Connection, document_id: i64) -> Result<(), IngestError> {
    let progress = jobs::progress(conn, document_id)?;
    if progress.active() > 0 {
        return Ok(());
    }
    let doc = match documents::get(conn, document_id) {
        Ok(d) => d,
        Err(manualhive_db::DbError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let failed = jobs::failed_for_document(conn, document_id)?;
    if let Some(prep) = failed.iter().find(|j| j.kind == Stage::Prepare.kind()) {
        let msg = prep
            .error
            .clone()
            .unwrap_or_else(|| "processing failed".into());
        documents::set_status(conn, document_id, DocStatus::Failed, Some(&msg))?;
        return Ok(());
    }
    if matches!(doc.status, DocStatus::Pending | DocStatus::Processing) {
        smooth_languages(conn, document_id)?;
        let error = failed.first().map(|j| {
            let pages: Vec<String> = failed
                .iter()
                .filter_map(|j| j.page_no)
                .map(|p| p.to_string())
                .collect();
            format!(
                "{} page(s) could not be processed ({}): {}",
                pages.len(),
                pages.join(", "),
                j.error.as_deref().unwrap_or("unknown error")
            )
        });
        documents::set_status(conn, document_id, DocStatus::Ready, error.as_deref())?;
    }
    Ok(())
}

/// Re-extracts what stored pages derive from the code rules, in one pass
/// over the pages, when the rules changed:
///
/// * the error codes of every page, when they were stored under other code
///   rules than [`manualhive_core::CODE_RULES_VERSION`] (setting
///   [`settings::CODE_RULES_VERSION`]; missing counts as version 1, the first
///   rules); every code card's key is recomputed first
///   ([`code_cards::rekey`]), so a card typed `F05-E01` is found as `F5E1`
///   and a kept card is matched under its new key;
/// * the suggested code cards of every page, when they were extracted under
///   other rules than [`codecards::CARD_RULES_VERSION`] (setting
///   [`settings::CODE_CARD_RULES_VERSION`]; missing counts as 0, so a library
///   from before code cards gets its suggestions on the first start).
///   Confirmed, hidden and edited cards are kept
///   ([`code_cards::set_extracted`]).
///
/// Codes depend on the page text and word boxes only (the codes of its
/// error-code table rows are added, see `page_codes`), so no file is opened,
/// and each page's table rows are read once for both. Returns
/// `(pages whose codes were re-extracted, pages whose cards were)`, each
/// `None` when that was current (or there were no pages yet: then only the
/// setting is written).
///
/// One short transaction per document, so a large library does not hold the
/// write lock for the whole run; the versions are written after the last
/// document, so an interrupted run is simply repeated (re-extraction is
/// idempotent).
pub fn refresh_code_rules(
    conn: &mut Connection,
) -> Result<(Option<usize>, Option<usize>), IngestError> {
    let codes_current = manualhive_core::CODE_RULES_VERSION;
    let cards_current = codecards::CARD_RULES_VERSION;
    let codes_stale =
        settings::get::<u32>(conn, settings::CODE_RULES_VERSION)?.unwrap_or(1) != codes_current;
    let cards_stale = settings::get::<u32>(conn, settings::CODE_CARD_RULES_VERSION)?.unwrap_or(0)
        != cards_current;
    if !codes_stale && !cards_stale {
        return Ok((None, None));
    }
    let docs: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT DISTINCT document_id FROM pages ORDER BY document_id")?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    // Kept cards get their new keys and identities first, so the pass below
    // finds a confirmed or edited card under the key its code now has and
    // adds no second suggestion next to it.
    if codes_stale {
        immediate(conn, |tx| Ok(code_cards::rekey(tx)?))?;
    }
    let mut n = 0;
    for doc in docs {
        n += immediate(conn, |tx| {
            let mut stmt =
                tx.prepare("SELECT page_no FROM pages WHERE document_id = ?1 ORDER BY page_no")?;
            let page_nos: Vec<i64> = stmt
                .query_map([doc], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for &page_no in &page_nos {
                let p = pages::get(tx, doc, page_no)?;
                let cards = codecards::extract_cards(&p.text, &p.words, p.width_pt, p.height_pt);
                if codes_stale {
                    pages::set_codes(tx, p.id, &page_codes(&p.text, &cards))?;
                }
                if cards_stale {
                    code_cards::set_extracted(tx, doc, page_no, &cards)?;
                }
            }
            Ok(page_nos.len())
        })?;
    }
    immediate(conn, |tx| {
        if codes_stale {
            settings::set(tx, settings::CODE_RULES_VERSION, &codes_current)?;
        }
        if cards_stale {
            settings::set(tx, settings::CODE_CARD_RULES_VERSION, &cards_current)?;
        }
        Ok(())
    })?;
    let visited = (n > 0).then_some(n);
    Ok((
        visited.filter(|_| codes_stale),
        visited.filter(|_| cards_stale),
    ))
}

/// The codes stored for a page: those in its text, then the codes of its
/// error-code table rows (`cards`) that the text rules do not report, such
/// as display codes (`dE`, `4C`), so the code index and search find those
/// pages by the code too.
fn page_codes(text: &str, cards: &[ExtractedCard]) -> Vec<pages::Code> {
    let mut out: Vec<pages::Code> = manualhive_core::extract_codes(text)
        .into_iter()
        .map(|c| pages::Code {
            raw: c.raw,
            normalized: c.normalized,
        })
        .collect();
    for card in cards {
        let normalized = manualhive_core::card_code_key(&card.code);
        if !normalized.is_empty() && !out.iter().any(|c| c.normalized == normalized) {
            out.push(pages::Code {
                raw: card.code.clone(),
                normalized,
            });
        }
    }
    out
}

/// Pages too short for language detection inherit their neighbours'
/// language ([`lang::smooth`]), once every page has been analyzed.
fn smooth_languages(conn: &Connection, document_id: i64) -> Result<(), IngestError> {
    let rows = pages::languages(conn, document_id)?;
    let input: Vec<lang::PageLang> = rows
        .iter()
        .map(|r| lang::PageLang {
            page_no: r.page_no,
            has_text: r.has_text,
            lang: r.lang.clone(),
        })
        .collect();
    for (page_no, l) in lang::smooth(&input) {
        if let Ok(i) = rows.binary_search_by_key(&page_no, |r| r.page_no) {
            pages::set_lang(conn, rows[i].id, Some(&l))?;
        }
    }
    Ok(())
}

/// A worker holding a document open yields the PDFium lock to another
/// waiting worker after this many pages (to an interactive waiter after
/// every page).
pub const WORKER_YIELD_PAGES: usize = 8;

/// Pages with fewer letters/digits than this in their text layer are OCR'd
/// (scanned pages often carry a tiny text layer such as a page number; a
/// digital page has at least a few words — "Page 1 of 7" is not OCR'd).
pub const MIN_TEXT_LAYER_CHARS: usize = 6;

fn alnum_count(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphanumeric()).count()
}

/// The stored page a later stage works on.
fn extracted_page(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
) -> Result<pages::Page, IngestError> {
    match pages::get(conn, document_id, page_no) {
        Ok(p) => Ok(p),
        Err(manualhive_db::DbError::NotFound(_)) => Err(IngestError::Pdf(format!(
            "page {page_no} has not been extracted"
        ))),
        Err(e) => Err(e.into()),
    }
}

/// A page result that stores nothing.
fn no_write() -> PageWrite {
    Box::new(|_| Ok(()))
}

impl Ingest {
    pub fn new(db: Database, cfg: IngestConfig) -> Arc<Self> {
        Arc::new(Ingest {
            db,
            cfg,
            wake: Mutex::new(0),
            cond: Condvar::new(),
            stop: AtomicBool::new(false),
            running_workers: AtomicUsize::new(0),
            handles: Mutex::new(Vec::new()),
            file_locks: std::array::from_fn(|_| Mutex::new(())),
        })
    }

    /// The lock that guards the derived files of `sha256` (see `file_locks`).
    fn file_lock(&self, sha256: &str) -> std::sync::MutexGuard<'_, ()> {
        let stripe = sha256.bytes().fold(0usize, |h, b| {
            h.wrapping_mul(31).wrapping_add(usize::from(b))
        }) % FILE_LOCK_STRIPES;
        self.file_locks[stripe]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// [`write_atomic`] for a derived file or thumbnail of `sha256`.
    fn write_derived(&self, sha256: &str, dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let _guard = self.file_lock(sha256);
        write_atomic(dest, bytes)
    }

    pub fn config(&self) -> &IngestConfig {
        &self.cfg
    }

    /// Startup recovery (call before [`start`](Self::start)): interrupted
    /// jobs are queued again (or failed when out of attempts), and documents
    /// left `pending` without jobs get one. Codes stored under older code
    /// rules are re-extracted ([`refresh_code_rules`]; a failure there is logged
    /// and does not keep interrupted jobs from being recovered).
    pub fn recover(&self) -> Result<jobs::Recovered, IngestError> {
        let mut conn = self.db.connect()?;
        match refresh_code_rules(&mut conn) {
            Ok((codes, cards)) => {
                if let Some(n) = codes {
                    tracing::info!(pages = n, "error codes re-extracted under new code rules");
                }
                if let Some(n) = cards {
                    tracing::info!(pages = n, "error-code cards re-extracted under new rules");
                }
            }
            Err(e) => tracing::error!("cannot re-extract error codes and cards: {e}"),
        }
        immediate(&mut conn, |tx| {
            let r = jobs::recover(tx)?;
            for d in &r.failed_documents {
                finish_if_idle(tx, *d)?;
            }
            for d in jobs::pending_documents_without_jobs(tx)? {
                enqueue_document(tx, d)?;
            }
            for n in &r.failed_nameplates {
                nameplates::set_failed(
                    tx,
                    *n,
                    "reading the photo was interrupted too often (the server stopped or crashed)",
                )?;
            }
            for n in jobs::pending_nameplates_without_jobs(tx)? {
                jobs::enqueue_nameplate(tx, n, nameplates::JOB_PRIORITY)?;
            }
            Ok(r)
        })
    }

    /// Starts the worker threads (once). Returns how many run. Without
    /// PDFium no worker starts and documents stay `pending`.
    pub fn start(self: &Arc<Self>) -> usize {
        if self.running_workers.load(Ordering::SeqCst) > 0 {
            return self.running_workers.load(Ordering::SeqCst);
        }
        if let Err(e) = pdf::engine() {
            tracing::warn!("ingest disabled: {e}");
            return 0;
        }
        let n = self.cfg.workers.max(1);
        for i in 0..n {
            let me = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name(format!("ingest-{i}"))
                .spawn(move || me.worker_loop());
            match spawned {
                Ok(h) => {
                    self.running_workers.fetch_add(1, Ordering::SeqCst);
                    self.handles
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(h);
                }
                Err(e) => tracing::error!("cannot start ingest worker: {e}"),
            }
        }
        self.running_workers.load(Ordering::SeqCst)
    }

    /// Wakes idle workers (after queueing jobs).
    pub fn notify(&self) {
        let mut g = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.wrapping_add(1);
        self.cond.notify_all();
    }

    /// Asks workers to stop after their current page; jobs they claimed but
    /// did not start go back to the queue (with no attempt counted), and so
    /// does a page whose OCR run is killed by the stop (its attempt is taken
    /// back). Work interrupted anyway is resumed by
    /// [`recover`](Self::recover) at the next start.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.notify();
    }

    /// [`stop`](Self::stop)s the workers and waits up to `timeout` for them
    /// to finish. Returns `false` when some worker is still busy (e.g. stuck
    /// in PDFium, which cannot be interrupted); its job is then resumed by
    /// [`recover`](Self::recover) at the next start.
    pub fn shutdown(&self, timeout: Duration) -> bool {
        self.stop();
        let handles = std::mem::take(&mut *self.handles.lock().unwrap_or_else(|e| e.into_inner()));
        let deadline = Instant::now() + timeout;
        while !handles.iter().all(JoinHandle::is_finished) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for h in handles {
            let _ = h.join();
        }
        true
    }

    /// Worker threads currently running.
    pub fn running_workers(&self) -> usize {
        self.running_workers.load(Ordering::SeqCst)
    }

    fn worker_loop(self: Arc<Self>) {
        while !self.stop.load(Ordering::SeqCst) {
            let seen = *self.wake.lock().unwrap_or_else(|e| e.into_inner());
            match self.run_once() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => tracing::error!("ingest worker: {e}"),
            }
            // Sleep until notified, or until the next delayed retry is due.
            let wait = self
                .db
                .connect()
                .ok()
                .and_then(|c| jobs::next_run_after(&c).ok().flatten())
                .map_or(Duration::from_secs(30), |at| {
                    Duration::from_millis(
                        u64::try_from(at - now_ms()).unwrap_or(0).clamp(50, 30_000),
                    )
                });
            let g = self.wake.lock().unwrap_or_else(|e| e.into_inner());
            if *g == seen && !self.stop.load(Ordering::SeqCst) {
                let _ = self.cond.wait_timeout(g, wait);
            }
        }
        self.running_workers.fetch_sub(1, Ordering::SeqCst);
    }

    /// Processes queued jobs on the calling thread until none is runnable.
    /// Returns the number of claimed batches (tests, tools).
    pub fn run_until_idle(&self) -> Result<usize, IngestError> {
        let mut n = 0;
        while self.run_once()? {
            n += 1;
        }
        Ok(n)
    }

    /// Claims and processes one batch of jobs. `Ok(false)` when nothing is
    /// runnable now (or the pipeline is stopping).
    pub fn run_once(&self) -> Result<bool, IngestError> {
        if self.stopping() {
            return Ok(false);
        }
        let mut conn = self.db.connect()?;
        let batch = self.cfg.batch.max(1);
        let claimed = immediate(&mut conn, |tx| Ok(jobs::claim(tx, batch)?))?;
        let Some(first) = claimed.first() else {
            return Ok(false);
        };
        match Stage::from_kind(&first.kind) {
            Some(Stage::Prepare) => {
                for (i, job) in claimed.iter().enumerate() {
                    if self.stopping() {
                        self.release(&mut conn, &claimed[i..])?;
                        break;
                    }
                    let mut started = false;
                    let r = guarded(|| self.prepare(&mut conn, job, &mut started));
                    if let Err(IngestError::Stopped) = r {
                        self.abandon(&mut conn, job, started, &claimed[i + 1..])?;
                        break;
                    }
                    self.settle(&mut conn, job, r, !started)?;
                }
            }
            Some(stage) => self.page_batch(&mut conn, stage, &claimed)?,
            None if first.kind == NAMEPLATE_JOB => {
                for (i, job) in claimed.iter().enumerate() {
                    if self.stopping() {
                        self.release(&mut conn, &claimed[i..])?;
                        break;
                    }
                    let mut started = false;
                    let r = guarded(|| self.nameplate(&mut conn, job, &mut started));
                    if let Err(IngestError::Stopped) = r {
                        self.abandon(&mut conn, job, started, &claimed[i + 1..])?;
                        break;
                    }
                    self.settle(&mut conn, job, r, !started)?;
                }
            }
            None => {
                for job in &claimed {
                    let err = IngestError::Pdf(format!("unknown job kind {:?}", job.kind));
                    self.settle(&mut conn, job, Err(err), true)?;
                }
            }
        }
        Ok(true)
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Gives claimed jobs that were not started back to the queue.
    fn release(&self, conn: &mut Connection, jobs_: &[Job]) -> Result<(), IngestError> {
        if jobs_.is_empty() {
            return Ok(());
        }
        immediate(conn, |tx| {
            for job in jobs_ {
                jobs::release(tx, job.id)?;
            }
            Ok(())
        })
    }

    /// The pipeline stopped while `job` was being worked on
    /// ([`IngestError::Stopped`]): the job goes back to the queue with the
    /// attempt it was charged taken back ([`jobs::unstart`]; a graceful stop
    /// is not the job's fault, unlike a crash), and the claimed jobs after
    /// it (`rest`, not started) are released.
    fn abandon(
        &self,
        conn: &mut Connection,
        job: &Job,
        started: bool,
        rest: &[Job],
    ) -> Result<(), IngestError> {
        immediate(conn, |tx| {
            if started {
                jobs::unstart(tx, job.id)?;
            } else {
                jobs::release(tx, job.id)?;
            }
            for j in rest {
                jobs::release(tx, j.id)?;
            }
            Ok(())
        })
    }

    /// Counts the attempt of a claimed job right before working on it.
    /// `false` when the job is gone (deleted with its document, recovered).
    fn begin(&self, conn: &mut Connection, job: &Job) -> Result<bool, IngestError> {
        immediate(conn, |tx| Ok(jobs::start(tx, job.id)?))
    }

    /// Records the outcome of a job that did not complete itself. With
    /// `count_attempt`, the job had not been [`begin`](Self::begin)-ed yet
    /// and the failed attempt is counted here.
    fn settle(
        &self,
        conn: &mut Connection,
        job: &Job,
        result: Result<(), IngestError>,
        count_attempt: bool,
    ) -> Result<(), IngestError> {
        let Err(err) = result else {
            return Ok(());
        };
        self.fail_job(
            conn,
            job,
            err.is_retryable(),
            &err.to_string(),
            count_attempt,
        )
    }

    /// Records a failed attempt of a job (see [`settle`](Self::settle)).
    fn fail_job(
        &self,
        conn: &mut Connection,
        job: &Job,
        retry: bool,
        msg: &str,
        count_attempt: bool,
    ) -> Result<(), IngestError> {
        immediate(conn, |tx| {
            if count_attempt {
                jobs::start(tx, job.id)?;
            }
            let outcome = jobs::fail(tx, job.id, msg, retry)?;
            match outcome {
                FailOutcome::Failed => {
                    tracing::warn!(job = job.id, kind = %job.kind, document = ?job.document_id, page = ?job.page_no, "job failed: {msg}");
                    if let Some(d) = job.document_id {
                        finish_if_idle(tx, d)?;
                    }
                    if let Some(n) = job.nameplate_id {
                        nameplates::set_failed(tx, n, msg)?;
                    }
                }
                FailOutcome::Retry(_) => {
                    tracing::info!(job = job.id, kind = %job.kind, "job will be retried: {msg}");
                }
                FailOutcome::Gone => {}
            }
            Ok(())
        })
    }

    fn document(&self, conn: &Connection, job: &Job) -> Result<Option<Document>, IngestError> {
        let Some(id) = job.document_id else {
            return Err(IngestError::Pdf("job without a document".into()));
        };
        match documents::get(conn, id) {
            Ok(d) => Ok(Some(d)),
            Err(manualhive_db::DbError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Removes the derived files of `sha256` when no document uses it any
    /// more. Workers call this after writing files for a document, so files
    /// written after its deletion's cleanup do not stay behind.
    fn sweep_if_unused(&self, sha256: &str) {
        let unused = self
            .db
            .connect()
            .map_err(IngestError::from)
            .and_then(|c| Ok(documents::get_by_sha256(&c, sha256)?.is_none()));
        match unused {
            Ok(true) => {
                if let Err(e) = self.remove_derived(sha256) {
                    tracing::warn!(sha256, "could not remove derived files: {e}");
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(sha256, "derived-file check failed: {e}"),
        }
    }

    /// The PDF to process for a document: the original, or for images the
    /// derived PDF (created on demand).
    pub fn source_pdf(&self, doc: &Document) -> Result<PathBuf, IngestError> {
        let original = path_for(&self.cfg.store_dir, &doc.sha256)
            .ok_or_else(|| IngestError::Pdf("invalid sha256".into()))?;
        if doc.mime == "application/pdf" {
            return Ok(original);
        }
        let derived = derived_pdf_path(&self.cfg.derived_dir, &doc.sha256)
            .ok_or_else(|| IngestError::Pdf("invalid sha256".into()))?;
        if !derived.is_file() {
            let bytes = std::fs::read(&original)?;
            let pdf = crate::imagewrap::image_to_pdf(&bytes)?;
            self.write_derived(&doc.sha256, &derived, &pdf)?;
        }
        Ok(derived)
    }

    /// A `nameplate` job: reads the draft's photo with tesseract (several
    /// rotations, see [`crate::nameplate::read`]) and stores the fields.
    /// The attempt is counted before tesseract starts (`started`). Without
    /// tesseract the job fails for good and the draft is left to be filled
    /// by hand.
    fn nameplate(
        &self,
        conn: &mut Connection,
        job: &Job,
        started: &mut bool,
    ) -> Result<(), IngestError> {
        let Some(id) = job.nameplate_id else {
            return Err(IngestError::Image("nameplate job without a draft".into()));
        };
        let draft = match nameplates::get(conn, id) {
            Ok(d) => d,
            Err(manualhive_db::DbError::NotFound(_)) => return Ok(()), // job went with it
            Err(e) => return Err(e.into()),
        };
        if !self.begin(conn, job)? {
            return Ok(());
        }
        *started = true;
        let Some(tess) = ocr::tesseract() else {
            return Err(IngestError::Ocr(
                "text recognition (tesseract) is not installed: fill in the fields by hand".into(),
            ));
        };
        let mut wanted = Languages::load(conn)?.tesseract_codes();
        if !wanted.contains(&"eng") {
            wanted.push("eng");
        }
        let Some(langs) = tess.lang_arg(&wanted) else {
            return Err(IngestError::Ocr(
                "text recognition has no languages installed: fill in the fields by hand".into(),
            ));
        };
        let brand_names: Vec<String> = manualhive_db::brands::list(conn)?
            .into_iter()
            .map(|b| b.name)
            .collect();
        let path = path_for(&self.cfg.store_dir, &draft.sha256)
            .ok_or_else(|| IngestError::Image("invalid photo hash".into()))?;
        let photo = std::fs::read(&path)?;
        let extra: Vec<&str> = brand_names.iter().map(String::as_str).collect();
        let reading =
            crate::nameplate::read(tess, &photo, &langs, &extra, self.cfg.ocr_timeout, &|| {
                self.stopping()
            })?;
        drop(photo);
        immediate(conn, |tx| {
            if jobs::is_running(tx, job.id)? {
                nameplates::set_ocr_result(
                    tx,
                    id,
                    &nameplates::OcrResult {
                        text: reading.text,
                        rotation: i64::from(reading.rotation),
                        fields: reading.fields,
                    },
                )?;
                jobs::complete(tx, job.id)?;
            }
            Ok(())
        })?;
        tracing::debug!(draft = id, "nameplate read");
        Ok(())
    }

    /// The document stage. `started` is set once the attempt is counted.
    fn prepare(
        &self,
        conn: &mut Connection,
        job: &Job,
        started: &mut bool,
    ) -> Result<(), IngestError> {
        let Some(doc) = self.document(conn, job)? else {
            return Ok(()); // deleted meanwhile; the job went with it
        };
        let result = self.prepare_doc(conn, job, &doc, started);
        self.sweep_if_unused(&doc.sha256);
        result
    }

    fn prepare_doc(
        &self,
        conn: &mut Connection,
        job: &Job,
        doc: &Document,
        started: &mut bool,
    ) -> Result<(), IngestError> {
        let engine = pdf::engine()?;
        // Count the attempt only once nothing else uses PDFium: a crash
        // while this worker waited for the lock is not this job's fault.
        let locked = engine.lock_background();
        let running = immediate(conn, |tx| {
            if !jobs::start(tx, job.id)? {
                return Ok(false);
            }
            jobs::clear_finished(tx, doc.id)?;
            documents::set_status(tx, doc.id, DocStatus::Processing, None)?;
            Ok(true)
        })?;
        if !running {
            return Ok(()); // deleted or recovered meanwhile
        }
        *started = true;
        let source = self.source_pdf(doc)?;
        let (count, meta, toc) = {
            let pdf = locked.open(&source)?;
            let count = pdf.page_count();
            if count == 0 {
                return Err(IngestError::Pdf("the PDF has no pages".into()));
            }
            if count > self.cfg.max_pages {
                return Err(IngestError::TooManyPages {
                    pages: count,
                    limit: self.cfg.max_pages,
                });
            }
            (count, pdf.metadata(), pdf.toc())
        };
        let count_i = count as i64;
        immediate(conn, |tx| {
            if !jobs::is_running(tx, job.id)? {
                return Ok(()); // deleted or recovered meanwhile
            }
            let meta = meta
                .as_object()
                .is_some_and(|m| !m.is_empty())
                .then_some(&meta);
            documents::set_pdf_info(tx, doc.id, count_i, meta)?;
            pages::set_toc(tx, doc.id, &toc)?;
            pages::truncate(tx, doc.id, count_i)?;
            code_cards::truncate_extracted(tx, doc.id, count_i)?;
            let first = PAGE_STAGES[0];
            for p in 1..=count_i {
                jobs::enqueue(tx, first.kind(), Some(doc.id), Some(p), first.priority())?;
            }
            jobs::complete(tx, job.id)?;
            finish_if_idle(tx, doc.id)
        })?;
        tracing::info!(document = doc.id, pages = count, "document prepared");
        Ok(())
    }

    /// Runs one per-page stage for one page. The heavy work happens here,
    /// outside any transaction; the returned [`PageWrite`] stores the result
    /// in the job's completion transaction. `pdf` is the opened source PDF
    /// for stages that [need it](Stage::needs_pdf). The job's attempt has
    /// been counted (`started`) unless the stage
    /// [starts itself](Stage::starts_itself); such a stage returns `None`
    /// when the job turned out to be gone.
    ///
    /// Adding a per-page stage = a [`Stage`] variant (kind, priority,
    /// `needs_pdf`), an entry in [`PAGE_STAGES`] and an arm here; batching,
    /// attempts, retries, follow-up jobs and document status are shared.
    fn run_page(
        &self,
        conn: &mut Connection,
        stage: Stage,
        doc: &Document,
        pdf: Option<&Doc>,
        job: &Job,
        started: &mut bool,
    ) -> Result<Option<PageWrite>, IngestError> {
        let page_no = job.page_no.unwrap_or(0);
        let need_pdf = || pdf.ok_or_else(|| IngestError::Pdf("the PDF is not open".into()));
        let index = usize::try_from(page_no - 1)
            .map_err(|_| IngestError::Pdf("job without a page".into()))?;
        match stage {
            Stage::PageText => {
                let pdf = need_pdf()?;
                if index >= pdf.page_count() {
                    return Err(IngestError::Pdf(format!("page {page_no} does not exist")));
                }
                let page = pdf.extract_page(index)?;
                self.cache_thumbnail(doc, pdf, index, page_no);
                let doc_id = doc.id;
                Ok(Some(Box::new(move |tx| {
                    pages::upsert(tx, doc_id, &page)?;
                    Ok(())
                })))
            }
            Stage::Ocr => self.ocr_page(conn, doc, job, index, started),
            Stage::Analyze => {
                let page = extracted_page(conn, doc.id, page_no)?;
                let lang = Languages::load(conn)?.detect(&page.text);
                let cards = codecards::extract_cards(
                    &page.text,
                    &page.words,
                    page.width_pt,
                    page.height_pt,
                );
                let codes = page_codes(&page.text, &cards);
                let (id, doc_id) = (page.id, doc.id);
                Ok(Some(Box::new(move |tx| {
                    pages::set_lang(tx, id, lang.as_deref())?;
                    pages::set_codes(tx, id, &codes)?;
                    code_cards::set_extracted(tx, doc_id, page_no, &cards)?;
                    Ok(())
                })))
            }
            Stage::Prepare => Err(IngestError::Pdf("prepare is not a page stage".into())),
        }
    }

    /// The OCR stage of one page: pages with a usable text layer are left
    /// alone; others are rendered at 300 dpi while holding the PDFium lock
    /// (the attempt is counted once the lock is held) and recognised by
    /// tesseract after the lock is released. The OCR text replaces the text
    /// layer only when it has more letters and digits.
    fn ocr_page(
        &self,
        conn: &mut Connection,
        doc: &Document,
        job: &Job,
        index: usize,
        started: &mut bool,
    ) -> Result<Option<PageWrite>, IngestError> {
        static WARNED: AtomicBool = AtomicBool::new(false);
        let page_no = job.page_no.unwrap_or(0);
        let page = extracted_page(conn, doc.id, page_no)?;
        let skip = |conn: &mut Connection, started: &mut bool| {
            *started = self.begin(conn, job)?;
            Ok(started.then(no_write))
        };
        if alnum_count(&page.text) >= MIN_TEXT_LAYER_CHARS {
            return skip(conn, started);
        }
        let Some(tess) = ocr::tesseract() else {
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!("tesseract is not installed: scanned pages get no text (OCR)");
            }
            return skip(conn, started);
        };
        let Some(langs) = tess.lang_arg(&Languages::load(conn)?.tesseract_codes()) else {
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!("tesseract has no languages installed: OCR disabled");
            }
            return skip(conn, started);
        };
        let engine = pdf::engine()?;
        let (image, dpi) = {
            let locked = engine.lock_background();
            if !self.begin(conn, job)? {
                return Ok(None);
            }
            *started = true;
            let pdf = locked.open(&self.source_pdf(doc)?)?;
            if index >= pdf.page_count() {
                return Err(IngestError::Pdf(format!("page {page_no} does not exist")));
            }
            let (w, h) = pdf.page_size(index)?;
            let dpi = ocr::render_dpi(w, h);
            (pdf.render_gray(index, dpi)?, dpi)
        }; // the PDFium lock is released here, before tesseract runs
        let result = tess.recognize(&image, dpi, &langs, self.cfg.ocr_timeout, &|| {
            self.stopping()
        })?;
        drop(image);
        if alnum_count(&result.text) <= alnum_count(&page.text) {
            return Ok(Some(no_write()));
        }
        let input = pages::PageInput {
            page_no,
            text: result.text,
            words: result.words,
            lang: None,
            has_text_layer: page.has_text_layer,
            ocr: true,
            width_pt: page.width_pt,
            height_pt: page.height_pt,
        };
        let doc_id = doc.id;
        tracing::debug!(document = doc_id, page = page_no, "page OCR'd");
        Ok(Some(Box::new(move |tx| {
            pages::upsert(tx, doc_id, &input)?;
            Ok(())
        })))
    }

    /// Renders and caches a page thumbnail unless cached (best effort).
    fn cache_thumbnail(&self, doc: &Document, pdf: &Doc, index: usize, page_no: i64) {
        let Some(path) = thumb_path(&self.cfg.cache_dir, &doc.sha256, page_no) else {
            return;
        };
        if path.is_file() {
            return;
        }
        match pdf
            .render(index, THUMB_WIDTH, THUMB_MAX_HEIGHT)
            .and_then(|img| pdf::encode_png(&img))
        {
            Ok(png) => {
                if let Err(e) = self.write_derived(&doc.sha256, &path, &png) {
                    tracing::warn!("cannot cache thumbnail {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!(document = doc.id, page = page_no, "thumbnail: {e}"),
        }
    }

    /// Fails every job of a batch with the same error (none was started).
    fn fail_all(
        &self,
        conn: &mut Connection,
        batch: &[Job],
        err: &IngestError,
    ) -> Result<(), IngestError> {
        let (retry, msg) = (err.is_retryable(), err.to_string());
        for job in batch {
            self.fail_job(conn, job, retry, &msg, true)?;
        }
        Ok(())
    }

    /// Runs a per-page stage for a batch of pages of one document. Each
    /// job's attempt is counted right before its page is worked on — for PDF
    /// stages while holding the PDFium lock — so a crash only charges the
    /// page being processed. PDF stages keep the file open between pages
    /// unless another thread waits for the PDFium lock (see the module
    /// docs). When the pipeline stops, the jobs not yet started go back to
    /// the queue.
    fn page_batch(
        &self,
        conn: &mut Connection,
        stage: Stage,
        batch: &[Job],
    ) -> Result<(), IngestError> {
        let doc = match guarded(|| self.document(conn, &batch[0])) {
            Ok(Some(d)) => d,
            Ok(None) => return Ok(()), // deleted; the jobs went with it
            Err(e) => return self.fail_all(conn, batch, &e),
        };
        let result = self.page_batch_doc(conn, stage, batch, &doc);
        self.sweep_if_unused(&doc.sha256);
        result
    }

    fn page_batch_doc(
        &self,
        conn: &mut Connection,
        stage: Stage,
        batch: &[Job],
        doc: &Document,
    ) -> Result<(), IngestError> {
        let engine = if stage.needs_pdf() {
            match pdf::engine() {
                Ok(e) => Some(e),
                Err(e) => return self.fail_all(conn, batch, &e),
            }
        } else {
            None
        };
        let mut pdf: Option<Doc> = None;
        // Pages worked on since the file was (re)opened.
        let mut pages_open = 0usize;
        for (i, job) in batch.iter().enumerate() {
            if self.stopping() {
                drop(pdf);
                return self.release(conn, &batch[i..]);
            }
            let mut started = false;
            if let Some(engine) = engine {
                let worker_turn = pages_open >= WORKER_YIELD_PAGES && engine.workers_waiting();
                if pdf.is_some() && (engine.contended() || worker_turn) {
                    // Someone waits for PDFium: close the file and let them in.
                    drop(pdf.take());
                    engine.yield_lock();
                }
                if pdf.is_none() {
                    pages_open = 0;
                    let locked = engine.lock_background();
                    // Counted once the lock is held; this page is charged
                    // for opening the file.
                    if !self.begin(conn, job)? {
                        continue;
                    }
                    started = true;
                    match guarded(|| locked.open(&self.source_pdf(doc)?)) {
                        Ok(p) => pdf = Some(p),
                        Err(e) => {
                            let (retry, msg) = (e.is_retryable(), e.to_string());
                            self.fail_job(conn, job, retry, &msg, false)?;
                            return self.fail_all(conn, &batch[i + 1..], &e);
                        }
                    }
                }
            }
            if !started && !stage.starts_itself() {
                if !self.begin(conn, job)? {
                    continue;
                }
                started = true;
            }
            pages_open += 1;
            let outcome =
                guarded(|| self.run_page(conn, stage, doc, pdf.as_ref(), job, &mut started));
            match outcome {
                Ok(None) => {} // gone (deleted with its document, recovered)
                Ok(Some(write)) => {
                    let page_no = job.page_no.unwrap_or(0);
                    immediate(conn, |tx| {
                        if !jobs::is_running(tx, job.id)? {
                            return Ok(());
                        }
                        write(tx)?;
                        if let Some(next) = stage.next_page_stage() {
                            jobs::enqueue(
                                tx,
                                next.kind(),
                                Some(doc.id),
                                Some(page_no),
                                next.priority(),
                            )?;
                        }
                        jobs::complete(tx, job.id)?;
                        finish_if_idle(tx, doc.id)
                    })?;
                }
                Err(IngestError::Stopped) => {
                    // Abandoned mid-way (OCR killed by a stop): not charged.
                    drop(pdf);
                    return self.abandon(conn, job, started, &batch[i + 1..]);
                }
                Err(e) => {
                    let panicked = matches!(e, IngestError::Panic(_));
                    self.settle(conn, job, Err(e), !started)?;
                    if panicked && pdf.is_some() {
                        // PDFium state is suspect after a panic: close the file
                        // and give the rest of the batch back to the queue.
                        drop(pdf);
                        return self.release(conn, &batch[i + 1..]);
                    }
                }
            }
        }
        Ok(())
    }

    /// Processing status of a document.
    pub fn status(
        &self,
        conn: &Connection,
        document_id: i64,
    ) -> Result<DocumentStatus, IngestError> {
        let doc = documents::get(conn, document_id)?;
        Ok(DocumentStatus {
            document_id,
            status: doc.status,
            error: doc.error,
            page_count: doc.page_count,
            pages: pages::count(conn, document_id)?,
            jobs: jobs::progress(conn, document_id)?,
            stages: jobs::progress_by_kind(conn, document_id)?,
            pdfium_available: pdf::available(),
            ocr_available: ocr::tesseract().is_some(),
        })
    }

    /// Path of a page thumbnail, rendering and caching it when missing.
    /// Blocking; panics are caught.
    pub fn thumbnail(&self, doc: &Document, page_no: i64) -> Result<PathBuf, IngestError> {
        let path = thumb_path(&self.cfg.cache_dir, &doc.sha256, page_no)
            .ok_or_else(|| IngestError::Pdf("invalid sha256".into()))?;
        if path.is_file() {
            return Ok(path);
        }
        guarded(|| {
            let source = self.source_pdf(doc)?;
            let pdf = pdf::engine()?.open(&source)?;
            let index = usize::try_from(page_no - 1).unwrap_or(usize::MAX);
            if index >= pdf.page_count() {
                return Err(IngestError::Pdf(format!("page {page_no} does not exist")));
            }
            let png = pdf::encode_png(&pdf.render(index, THUMB_WIDTH, THUMB_MAX_HEIGHT)?)?;
            drop(pdf);
            self.write_derived(&doc.sha256, &path, &png)?;
            // The document may have been deleted (and its files removed)
            // while this rendered.
            self.sweep_if_unused(&doc.sha256);
            if !path.is_file() {
                return Err(IngestError::Pdf("the document was deleted".into()));
            }
            Ok(path)
        })
    }

    /// Removes derived files and cached thumbnails of a stored file (after
    /// its document was deleted). Missing files are not an error.
    pub fn remove_derived(&self, sha256: &str) -> std::io::Result<()> {
        let _guard = self.file_lock(sha256);
        if let Some(p) = derived_pdf_path(&self.cfg.derived_dir, sha256) {
            match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        if let Some(d) = thumb_dir(&self.cfg.cache_dir, sha256) {
            match std::fs::remove_dir_all(&d) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_model() {
        for s in Stage::ALL {
            assert_eq!(Stage::from_kind(s.kind()), Some(*s));
        }
        assert_eq!(Stage::from_kind("nope"), None);
        assert_eq!(Stage::Prepare.next_page_stage(), None);
        assert_eq!(PAGE_STAGES[0], Stage::PageText);
        assert_eq!(Stage::PageText.next_page_stage(), Some(Stage::Ocr));
        assert_eq!(Stage::Ocr.next_page_stage(), Some(Stage::Analyze));
        assert_eq!(Stage::Analyze.next_page_stage(), None);
        assert!(Stage::Prepare.priority() > Stage::PageText.priority());
        assert!(Stage::Ocr.priority() < Stage::Analyze.priority());
        assert!(Stage::PageText.needs_pdf());
        assert!(!Stage::Ocr.needs_pdf() && Stage::Ocr.starts_itself());
        assert!(!Stage::Analyze.needs_pdf() && !Stage::Analyze.starts_itself());
    }

    #[test]
    fn paths_and_atomic_writes() {
        let dir = tempfile::tempdir().unwrap();
        let sha = "ab".repeat(32);
        let p = derived_pdf_path(dir.path(), &sha).unwrap();
        assert!(p.ends_with(format!("sha256/ab/{sha}.pdf")));
        assert_eq!(derived_pdf_path(dir.path(), "../x"), None);
        let t = thumb_path(dir.path(), &sha, 3).unwrap();
        assert!(t.ends_with(format!("thumbs/sha256/ab/{sha}/3-w320.png")));
        write_atomic(&t, b"png").unwrap();
        assert_eq!(std::fs::read(&t).unwrap(), b"png");
        write_atomic(&t, b"png2").unwrap();
        assert_eq!(std::fs::read(&t).unwrap(), b"png2");
        assert_eq!(std::fs::read_dir(t.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(
            guarded::<()>(|| panic!("bad page"))
                .unwrap_err()
                .to_string(),
            "processing crashed: bad page"
        );
    }
}
