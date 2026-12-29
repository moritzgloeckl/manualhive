//! Manual Hive search: a page-level Tantivy index.
//!
//! The index is **derived data**. SQLite is the source of truth; the index
//! lives under `<data>/index/v<SCHEMA_VERSION>` so that a schema change simply
//! starts a fresh directory that is rebuilt from SQLite, and a marker file
//! ([`MARKER_FILE`]) records that a full build completed. A missing, partial
//! or unreadable index is rebuilt (in the background when the server runs
//! [`Search::start`]; `manualhive reindex` rebuilds on demand).
//!
//! # Keeping the index current
//!
//! SQLite triggers queue every change to what a page's index entry holds
//! (page text/language, codes, device links, document deletion) in the
//! `search_queue` table, in the same transaction as the change (see
//! `manualhive_db::search_queue`). The indexer — one [`IndexWriter`] owned by
//! the process — applies queued entries in batches, commits once per batch,
//! reloads the searcher and only then deletes the applied queue rows, so a
//! crash anywhere just repeats work. This covers ingest, reprocessing, code
//! re-extraction, deletes and link changes without any write path having to
//! remember the index; pages become searchable as soon as their text is
//! extracted and gain stemming/codes when the Analyze stage stores them.
//!
//! Queries: see [`query`]; snippets: see [`snippet`].

pub mod fixtures;
pub mod query;
pub mod schema;
pub mod snippet;
pub mod synonyms;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use manualhive_db::{Database, DbError, pages, search_queue};
use serde::{Deserialize, Serialize};
use tantivy::collector::{Count, TopDocs};
use tantivy::schema::Value;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument};

pub use query::{MAX_QUERY_LEN, ParsedQuery};
pub use schema::Fields;
pub use snippet::{MatchKind, PageMatch, Snippet};
pub use synonyms::Synonyms;

/// How each of `words` (a page's words in reading order, e.g. its stored
/// word boxes) matches query `q`, with the same rules as search and its
/// snippet highlighter (codes incl. OCR-confusable spellings, phrases,
/// stems in `lang`, household synonyms, prefix, fuzzy). `None` for words
/// that do not match.
pub fn match_words<S: AsRef<str>>(
    q: &str,
    words: &[S],
    lang: Option<&str>,
    synonyms: &Synonyms,
) -> Vec<Option<MatchKind>> {
    let parsed = ParsedQuery::parse_with(q, synonyms);
    if parsed.is_empty() {
        return vec![None; words.len()];
    }
    snippet::Matcher::new(&parsed).words(words, lang)
}

/// Version of the index schema. Bump it whenever fields, analyzers or what
/// is indexed per page change.
pub const SCHEMA_VERSION: u32 = 5;

/// Directory holding all index versions inside the data directory.
pub const INDEX_DIR: &str = "index";

/// Marker written into the index directory after a complete build.
pub const MARKER_FILE: &str = "manualhive-index.json";

/// Queue entries applied per index commit.
const BATCH: usize = 2000;
/// How often the indexer looks at the queue when nobody notifies it.
const POLL: Duration = Duration::from_millis(1000);
/// Short pause after a notification so a burst of changes shares a commit.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// Indexing memory budget (one indexing thread).
const WRITER_MEMORY: usize = 48_000_000;

/// Directory of the current index version.
pub fn index_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(INDEX_DIR).join(format!("v{SCHEMA_VERSION}"))
}

/// Index directories of other (stale) schema versions that can be deleted.
pub fn stale_index_dirs(data_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let root = data_dir.join(INDEX_DIR);
    let current = index_dir(data_dir);
    let mut stale = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(stale),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        let is_version_dir = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix('v'))
            .is_some_and(|n| n.parse::<u32>().is_ok());
        if is_version_dir && path.is_dir() && path != current {
            stale.push(path);
        }
    }
    stale.sort();
    Ok(stale)
}

/// Removes index directories of other schema versions, except those whose
/// writer lock some process holds (e.g. an older server still running on
/// them). Call only while holding the current version's writer lock.
fn prune_stale_dirs(data_dir: &Path) {
    let stale = match stale_index_dirs(data_dir) {
        Ok(stale) => stale,
        Err(e) => {
            tracing::warn!("cannot list old search indexes: {e}");
            return;
        }
    };
    for dir in stale {
        match writer_lock_held(&dir) {
            Ok(false) => {}
            Ok(true) => {
                tracing::warn!(dir = %dir.display(), "old search index in use; not removing it");
                continue;
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), "cannot check old search index ({e}); not removing it");
                continue;
            }
        }
        tracing::info!(dir = %dir.display(), "removing old search index");
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(dir = %dir.display(), "cannot remove old search index: {e}");
        }
    }
}

/// Errors of the search index.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("search index error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),
    #[error("the search index is in use by another process (is the server running?)")]
    Locked,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<manualhive_db::rusqlite::Error> for SearchError {
    fn from(e: manualhive_db::rusqlite::Error) -> Self {
        SearchError::Db(e.into())
    }
}

pub type Result<T, E = SearchError> = std::result::Result<T, E>;

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    schema_version: u32,
    complete: bool,
}

fn marker_ok(dir: &Path) -> bool {
    std::fs::read(dir.join(MARKER_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Marker>(&b).ok())
        .is_some_and(|m| m.schema_version == SCHEMA_VERSION && m.complete)
}

fn write_marker(dir: &Path) -> std::io::Result<()> {
    let tmp = dir.join(format!("{MARKER_FILE}.tmp"));
    let body = serde_json::to_vec(&Marker {
        schema_version: SCHEMA_VERSION,
        complete: true,
    })
    .map_err(std::io::Error::other)?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, dir.join(MARKER_FILE))
}

fn remove_marker(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join(MARKER_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Opens the index in `dir` when it is complete and of this schema;
/// otherwise wipes the directory and creates an empty one. Returns whether a
/// full rebuild is needed.
fn open_dir(dir: &Path) -> Result<(Index, bool)> {
    let (schema, _) = schema::build_schema();
    if marker_ok(dir) {
        match Index::open_in_dir(dir) {
            Ok(index) if index.schema() == schema => return Ok((index, false)),
            Ok(_) => {
                tracing::warn!(dir = %dir.display(), "search index schema differs; rebuilding")
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), "search index unreadable ({e}); rebuilding")
            }
        }
    }
    if dir.exists() {
        // Never wipe an index another process is writing (e.g. a server
        // still building it, so without a marker yet).
        if writer_lock_held(dir)? {
            return Err(SearchError::Locked);
        }
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    Ok((Index::create_in_dir(dir, schema)?, true))
}

/// Tantivy's writer lock file (an exclusive `flock` while a writer lives).
const WRITER_LOCK_FILE: &str = ".tantivy-writer.lock";

/// Whether some writer (in any process) holds the index in `dir`.
fn writer_lock_held(dir: &Path) -> Result<bool> {
    let file = match std::fs::File::open(dir.join(WRITER_LOCK_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// A search request.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchRequest {
    pub q: String,
    /// Only pages of documents linked to this device.
    pub device: Option<i64>,
    /// Only pages of documents linked to any of these devices (the devices
    /// of a location, for "Ask" in a location's scope). An empty
    /// list matches no page.
    pub devices: Option<Vec<i64>>,
    /// Only pages of this document.
    pub document: Option<i64>,
    /// Only pages of documents in these spaces (the caller's
    /// spaces). An empty list matches no page; `None`: every space.
    pub spaces: Option<Vec<i64>>,
    pub limit: usize,
    pub offset: usize,
    /// Target snippet length in characters.
    pub snippet_chars: usize,
    /// "My language only": hide pages whose language is known and not this
    /// one (ISO 639-1); they are counted in
    /// [`SearchResults::hidden_other_languages`]. Pages of unknown language
    /// stay visible.
    pub lang_only: Option<String>,
    /// Documents left out entirely, as if they were not indexed: `total`,
    /// `hidden_other_languages` and pagination never count them (the home
    /// network's reader does not see receipts or warranty papers).
    pub exclude_documents: Vec<i64>,
    /// Only these pages `(document, page)`, if set: whether (and how) they
    /// match. Their scores are those of the unrestricted search.
    pub only_pages: Option<Vec<(i64, i64)>>,
    /// Pages left out of the results, `total` and pagination (pages already
    /// shown elsewhere). The order of the rest is unchanged.
    pub exclude_pages: Vec<(i64, i64)>,
    /// Also search the pages' AI text (off for the home network's
    /// guests, who get no AI-derived results).
    pub ai_text: bool,
    /// With `ai_text`, also search the AI text no reader may see yet
    /// (unreviewed figure text): for editors only.
    pub ai_review: bool,
}

impl SearchRequest {
    pub fn new(q: impl Into<String>) -> Self {
        SearchRequest {
            q: q.into(),
            device: None,
            devices: None,
            document: None,
            spaces: None,
            limit: 20,
            offset: 0,
            snippet_chars: 180,
            lang_only: None,
            exclude_documents: Vec::new(),
            only_pages: None,
            exclude_pages: Vec::new(),
            ai_text: true,
            ai_review: false,
        }
    }
}

/// One matching page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    pub document_id: i64,
    pub page_no: i64,
    pub space_id: i64,
    pub device_ids: Vec<i64>,
    pub lang: Option<String>,
    pub score: f32,
    pub snippet: Snippet,
    /// Code keys of the query found on this page.
    pub codes: Vec<String>,
    /// Best way the page matched (code, phrase, text, stem, prefix, fuzzy;
    /// `ai`: only its AI text matched, see [`Hit::ai`]).
    pub source: MatchKind,
    /// Where in the AI text the match is, when the snippet comes from it.
    pub ai: Option<AiOrigin>,
}

/// The piece of a page's AI text a hit was found in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiOrigin {
    /// `summary`, `keywords`, `question` or `outline`; `figure` or `photo`
    /// for the description of a figure or photo, `figure_labels` or
    /// `photo_labels` for the printed labels of an unreviewed one;
    /// `text` for a hit
    /// found by meaning in the page's AI text as a whole.
    pub kind: String,
    /// The language the AI text is written in.
    pub lang: String,
    /// The figure described (`figure` and `photo`).
    pub figure: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchResults {
    /// Number of matching pages.
    pub total: usize,
    pub hits: Vec<Hit>,
    /// Matching pages hidden by [`SearchRequest::lang_only`].
    pub hidden_other_languages: usize,
}

/// The page index plus its single writer and (once started) the indexer
/// thread. Cheap to clone.
#[derive(Clone)]
pub struct Search {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Search {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Search")
            .field("dir", &self.inner.dir)
            .field("needs_rebuild", &self.inner.needs_rebuild)
            .finish_non_exhaustive()
    }
}

struct Inner {
    db: Database,
    /// `None` for an in-memory index (fallback when the directory is unusable).
    dir: Option<PathBuf>,
    index: Index,
    reader: IndexReader,
    fields: Fields,
    /// The process's only writer; its lock also serialises index work.
    writer: Mutex<IndexWriter>,
    needs_rebuild: AtomicBool,
    rebuilding: AtomicBool,
    stop: AtomicBool,
    wake: Mutex<bool>,
    cond: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
    /// The synonym groups last loaded from SQLite, analyzed.
    synonyms: Mutex<Arc<Synonyms>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Search {
    /// Opens (or creates) the index of `data_dir`, deleting index
    /// directories of other schema versions. Fails with
    /// [`SearchError::Locked`] when another process holds the writer.
    pub fn open(data_dir: &Path, db: Database) -> Result<Search> {
        let dir = index_dir(data_dir);
        let (index, needs_rebuild) = open_dir(&dir)?;
        let search = match Self::from_index(db.clone(), Some(dir.clone()), index, needs_rebuild) {
            Err(SearchError::Locked) => Err(SearchError::Locked),
            Err(e) if !needs_rebuild => {
                // Opened but unusable (e.g. damaged segment files): start over.
                tracing::warn!(dir = %dir.display(), "search index unusable ({e}); rebuilding");
                remove_marker(&dir)?;
                let (index, _) = open_dir(&dir)?;
                Self::from_index(db, Some(dir), index, true)
            }
            other => other,
        }?;
        // Only now, holding this data directory's writer lock, are old
        // versions removed; a process refused above never deletes anything.
        prune_stale_dirs(data_dir);
        Ok(search)
    }

    /// An in-memory index (filled by a rebuild).
    pub fn open_in_ram(db: Database) -> Result<Search> {
        let (schema, _) = schema::build_schema();
        Self::from_index(db, None, Index::create_in_ram(schema), true)
    }

    /// [`open`](Self::open), falling back to an in-memory index (rebuilt
    /// from SQLite) when the directory cannot be used, so search keeps
    /// working. [`SearchError::Locked`] is not recovered from: another
    /// process (a second server, `manualhive reindex`) owns the index, and
    /// a second indexer would drain the shared change queue behind its back.
    ///
    /// On a fallback the on-disk index is marked incomplete (its marker is
    /// removed), because the in-memory indexer consumes queued changes that
    /// the disk index then never sees; the next successful open rebuilds it.
    pub fn open_or_in_ram(data_dir: &Path, db: Database) -> Result<Search> {
        match Self::open(data_dir, db.clone()) {
            Ok(s) => Ok(s),
            Err(SearchError::Locked) => Err(SearchError::Locked),
            Err(e) => Self::fall_back_to_ram(data_dir, db, &e),
        }
    }

    fn fall_back_to_ram(data_dir: &Path, db: Database, e: &SearchError) -> Result<Search> {
        tracing::error!("cannot open the search index ({e}); using a temporary in-memory index");
        let dir = index_dir(data_dir);
        // `remove_marker` already absorbs NotFound; NotADirectory (the index
        // path, or a parent, is a file) means there is no disk index to mark,
        // so only it is silenced. Every other error (permissions, I/O) is
        // logged but not fatal: the in-memory index works regardless, and a
        // disk index whose marker survived is at worst stale until the next
        // `manualhive reindex`.
        if let Err(e) = remove_marker(&dir)
            && !matches!(e.kind(), std::io::ErrorKind::NotADirectory)
        {
            tracing::warn!(
                dir = %dir.display(),
                "cannot mark the search index for a rebuild: {e}"
            );
        }
        Self::open_in_ram(db)
    }

    fn from_index(
        db: Database,
        dir: Option<PathBuf>,
        index: Index,
        needs_rebuild: bool,
    ) -> Result<Search> {
        schema::register_tokenizers(&index);
        let (_, fields) = schema::build_schema();
        let writer = match index.writer_with_num_threads(1, WRITER_MEMORY) {
            Ok(w) => w,
            Err(tantivy::TantivyError::LockFailure(..)) => return Err(SearchError::Locked),
            Err(e) => return Err(e.into()),
        };
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Search {
            inner: Arc::new(Inner {
                db,
                dir,
                index,
                reader,
                fields,
                writer: Mutex::new(writer),
                needs_rebuild: AtomicBool::new(needs_rebuild),
                rebuilding: AtomicBool::new(false),
                stop: AtomicBool::new(false),
                wake: Mutex::new(false),
                cond: Condvar::new(),
                handle: Mutex::new(None),
                synonyms: Mutex::new(Arc::new(Synonyms::default())),
            }),
        })
    }

    /// Whether a full rebuild is pending or running (results may be
    /// incomplete).
    pub fn is_rebuilding(&self) -> bool {
        self.inner.needs_rebuild.load(Ordering::SeqCst)
            || self.inner.rebuilding.load(Ordering::SeqCst)
    }

    /// Number of indexed pages (as of the last commit).
    pub fn num_pages(&self) -> u64 {
        self.inner.reader.searcher().num_docs()
    }

    /// Starts the background indexer (rebuild if needed, then the queue).
    pub fn start(&self) {
        let mut handle = lock(&self.inner.handle);
        if handle.is_some() {
            return;
        }
        self.inner.stop.store(false, Ordering::SeqCst);
        // The thread holds only a weak handle: dropping every `Search` ends it.
        let weak = Arc::downgrade(&self.inner);
        match std::thread::Builder::new()
            .name("search-indexer".into())
            .spawn(move || indexer_loop(&weak))
        {
            Ok(h) => *handle = Some(h),
            Err(e) => tracing::error!("cannot start the search indexer: {e}"),
        }
    }

    /// Wakes the indexer (after a change that should be searchable soon).
    pub fn notify(&self) {
        *lock(&self.inner.wake) = true;
        self.inner.cond.notify_all();
    }

    /// Stops the indexer thread and waits for it.
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        self.notify();
        if let Some(h) = lock(&self.inner.handle).take() {
            let _ = h.join();
        }
    }

    /// One unit of indexer work: the pending rebuild, else one queue batch.
    /// Returns the number of queue entries (or pages) handled.
    fn step(&self) -> Result<usize> {
        if self.inner.needs_rebuild.load(Ordering::SeqCst) {
            return self.rebuild();
        }
        self.apply_batch()
    }

    /// Applies everything queued (and a pending rebuild) synchronously.
    /// Returns the number of queue entries applied.
    pub fn sync(&self) -> Result<usize> {
        if self.inner.needs_rebuild.load(Ordering::SeqCst) {
            self.rebuild()?;
        }
        let mut total = 0;
        loop {
            let n = self.apply_batch()?;
            total += n;
            if n < BATCH {
                return Ok(total);
            }
        }
    }

    /// Rebuilds the whole index from SQLite (one consistent snapshot) and
    /// drops the queue entries that snapshot already contains. Searches keep
    /// seeing the previous index until the rebuild commits. Returns the
    /// number of pages indexed.
    pub fn rebuild(&self) -> Result<usize> {
        let mut writer = lock(&self.inner.writer);
        self.inner.rebuilding.store(true, Ordering::SeqCst);
        let result = self.rebuild_locked(&mut writer);
        if result.is_err() {
            let _ = writer.rollback();
        }
        self.inner.rebuilding.store(false, Ordering::SeqCst);
        result
    }

    fn rebuild_locked(&self, writer: &mut IndexWriter) -> Result<usize> {
        // The rebuild is complete only once the marker is written again.
        if let Some(dir) = &self.inner.dir {
            remove_marker(dir)?;
        }
        let mut conn = self.inner.db.connect()?;
        let started = std::time::Instant::now();
        let (n, up_to) = {
            let tx = conn.transaction()?;
            let up_to = search_queue::max_id(&tx)?;
            writer.delete_all_documents()?;
            let mut n = 0usize;
            let fields = &self.inner.fields;
            let mut add_err: Option<tantivy::TantivyError> = None;
            pages::for_each_index_page(&tx, None, |p| {
                if let Err(e) = writer.add_document(fields.document(&p)) {
                    add_err = Some(e);
                    return Err(DbError::Invalid("indexing stopped".into()));
                }
                n += 1;
                Ok(())
            })
            .map_err(|e| {
                add_err
                    .take()
                    .map_or(SearchError::from(e), SearchError::from)
            })?;
            tx.finish()?;
            (n, up_to)
        };
        writer.commit()?;
        self.inner.reader.reload()?;
        if let Some(dir) = &self.inner.dir {
            write_marker(dir)?;
        }
        self.inner.needs_rebuild.store(false, Ordering::SeqCst);
        search_queue::clear_up_to(&conn, up_to)?;
        tracing::info!(
            pages = n,
            ms = started.elapsed().as_millis() as u64,
            "search index rebuilt"
        );
        Ok(n)
    }

    /// Applies one batch of queued changes; returns how many were applied.
    fn apply_batch(&self) -> Result<usize> {
        let mut writer = lock(&self.inner.writer);
        let mut conn = self.inner.db.connect()?;
        let entries = search_queue::pending(&conn, BATCH)?;
        if entries.is_empty() {
            return Ok(0);
        }
        let result = (|| -> Result<()> {
            let tx = conn.transaction()?;
            let fields = &self.inner.fields;
            let whole: HashSet<i64> = entries
                .iter()
                .filter(|e| e.page_no.is_none())
                .map(|e| e.document_id)
                .collect();
            for &doc in &whole {
                writer.delete_term(fields.doc_term(doc));
                let mut add_err = None;
                pages::for_each_index_page(&tx, Some(doc), |p| {
                    if let Err(e) = writer.add_document(fields.document(&p)) {
                        add_err = Some(e);
                        return Err(DbError::Invalid("indexing stopped".into()));
                    }
                    Ok(())
                })
                .map_err(|e| {
                    add_err
                        .take()
                        .map_or(SearchError::from(e), SearchError::from)
                })?;
            }
            for e in &entries {
                let Some(page_no) = e.page_no else { continue };
                if whole.contains(&e.document_id) {
                    continue;
                }
                writer.delete_term(fields.key_term(e.document_id, page_no));
                if let Some(p) = pages::index_page(&tx, e.document_id, page_no)? {
                    writer.add_document(fields.document(&p))?;
                }
            }
            tx.finish()?;
            writer.commit()?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = writer.rollback();
            return Err(e);
        }
        self.inner.reader.reload()?;
        let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
        search_queue::remove(&conn, &ids)?;
        Ok(entries.len())
    }

    /// The household synonym groups, analyzed. They are read from SQLite
    /// on every call (a small table) and re-analyzed only when they changed.
    pub fn synonyms(&self) -> Result<Arc<Synonyms>> {
        let conn = self.inner.db.connect()?;
        let groups = manualhive_db::synonyms::all_terms(&conn)?;
        let mut cached = lock(&self.inner.synonyms);
        if !cached.is_for(&groups) {
            *cached = Arc::new(Synonyms::new(groups));
        }
        Ok(cached.clone())
    }

    /// Runs a search (CPU-bound; call from a blocking thread).
    pub fn search(&self, req: &SearchRequest) -> Result<SearchResults> {
        let synonyms = self.synonyms()?;
        let parsed = ParsedQuery::parse_with(&req.q, &synonyms);
        if parsed.is_empty() || req.limit == 0 {
            return Ok(SearchResults {
                total: 0,
                hits: Vec::new(),
                hidden_other_languages: 0,
            });
        }
        let searcher = self.inner.reader.searcher();
        let results = self.run(&searcher, &parsed, req)?;
        // A code-shaped last word is exact first; only when that finds
        // nothing (in any language) is it retried as a prefix.
        if results.total == 0
            && results.hidden_other_languages == 0
            && req.only_pages.is_none()
            && req.exclude_pages.is_empty()
            && let Some(fallback) = parsed.code_prefix_fallback()
        {
            return self.run(&searcher, &fallback, req);
        }
        Ok(results)
    }

    /// Pages whose language is known and is not `lang` (`nb`/`no` count as
    /// one language).
    fn other_languages(&self, lang: &str) -> Result<Box<dyn tantivy::query::Query>> {
        use tantivy::query::{BooleanQuery, Occur, RegexQuery, TermQuery};
        let fields = &self.inner.fields;
        let lang = lang.trim().to_ascii_lowercase();
        let same: Vec<&str> = match lang.as_str() {
            "no" | "nb" | "nn" => vec!["no", "nb", "nn"],
            l => vec![l],
        };
        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = vec![(
            Occur::Must,
            Box::new(RegexQuery::from_pattern(".+", fields.lang)?),
        )];
        for l in same {
            clauses.push((
                Occur::MustNot,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(fields.lang, l),
                    tantivy::schema::IndexRecordOption::Basic,
                )),
            ));
        }
        Ok(Box::new(BooleanQuery::new(clauses)))
    }

    fn run(
        &self,
        searcher: &tantivy::Searcher,
        parsed: &ParsedQuery,
        req: &SearchRequest,
    ) -> Result<SearchResults> {
        use tantivy::query::{BooleanQuery, Occur};
        let fields = &self.inner.fields;
        let mut query = parsed.build(fields, req.device, req.document, req.ai_text, req.ai_review);
        if !req.exclude_documents.is_empty() {
            use tantivy::query::TermQuery;
            let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
                vec![(Occur::Must, query)];
            for id in &req.exclude_documents {
                clauses.push((
                    Occur::MustNot,
                    Box::new(TermQuery::new(
                        fields.doc_term(*id),
                        tantivy::schema::IndexRecordOption::Basic,
                    )),
                ));
            }
            query = Box::new(BooleanQuery::new(clauses));
        }
        if !req.exclude_pages.is_empty() {
            use tantivy::query::TermQuery;
            let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
                vec![(Occur::Must, query)];
            for &(doc, page) in &req.exclude_pages {
                clauses.push((
                    Occur::MustNot,
                    Box::new(TermQuery::new(
                        fields.key_term(doc, page),
                        tantivy::schema::IndexRecordOption::Basic,
                    )),
                ));
            }
            query = Box::new(BooleanQuery::new(clauses));
        }
        if let Some(only) = &req.only_pages {
            use tantivy::query::{ConstScoreQuery, TermQuery};
            let keys: Vec<(Occur, Box<dyn tantivy::query::Query>)> = only
                .iter()
                .map(|&(doc, page)| {
                    let q: Box<dyn tantivy::query::Query> = Box::new(TermQuery::new(
                        fields.key_term(doc, page),
                        tantivy::schema::IndexRecordOption::Basic,
                    ));
                    (Occur::Should, q)
                })
                .collect();
            // A filter only: it adds nothing to the score.
            let filter = ConstScoreQuery::new(Box::new(BooleanQuery::new(keys)), 0.0);
            query = Box::new(BooleanQuery::new(vec![
                (Occur::Must, query),
                (Occur::Must, Box::new(filter)),
            ]));
        }
        if let Some(spaces) = &req.spaces {
            use tantivy::query::{ConstScoreQuery, EmptyQuery, TermQuery};
            let any: Box<dyn tantivy::query::Query> = if spaces.is_empty() {
                Box::new(EmptyQuery)
            } else {
                let terms: Vec<(Occur, Box<dyn tantivy::query::Query>)> = spaces
                    .iter()
                    .map(|&s| {
                        let q: Box<dyn tantivy::query::Query> = Box::new(TermQuery::new(
                            fields.space_term(s),
                            tantivy::schema::IndexRecordOption::Basic,
                        ));
                        (Occur::Should, q)
                    })
                    .collect();
                Box::new(BooleanQuery::new(terms))
            };
            // A filter only: it adds nothing to the score.
            let filter = ConstScoreQuery::new(any, 0.0);
            query = Box::new(BooleanQuery::new(vec![
                (Occur::Must, query),
                (Occur::Must, Box::new(filter)),
            ]));
        }
        if let Some(devices) = &req.devices {
            use tantivy::query::{ConstScoreQuery, EmptyQuery, TermQuery};
            let any: Box<dyn tantivy::query::Query> = if devices.is_empty() {
                Box::new(EmptyQuery)
            } else {
                let terms: Vec<(Occur, Box<dyn tantivy::query::Query>)> = devices
                    .iter()
                    .map(|&d| {
                        let q: Box<dyn tantivy::query::Query> = Box::new(TermQuery::new(
                            fields.device_term(d),
                            tantivy::schema::IndexRecordOption::Basic,
                        ));
                        (Occur::Should, q)
                    })
                    .collect();
                Box::new(BooleanQuery::new(terms))
            };
            // A filter only: it adds nothing to the score.
            let filter = ConstScoreQuery::new(any, 0.0);
            query = Box::new(BooleanQuery::new(vec![
                (Occur::Must, query),
                (Occur::Must, Box::new(filter)),
            ]));
        }
        let mut hidden_other_languages = 0;
        if let Some(lang) = req.lang_only.as_deref().filter(|l| !l.trim().is_empty()) {
            let hidden = BooleanQuery::new(vec![
                (Occur::Must, query.box_clone()),
                (Occur::Must, self.other_languages(lang)?),
            ]);
            hidden_other_languages = searcher.search(&hidden, &Count)?;
            query = Box::new(BooleanQuery::new(vec![
                (Occur::Must, query),
                (Occur::MustNot, self.other_languages(lang)?),
            ]));
        }
        let (top, total) = searcher.search(
            &query,
            &(
                TopDocs::with_limit(req.limit)
                    .and_offset(req.offset)
                    .order_by_score(),
                Count,
            ),
        )?;
        let mut matcher = snippet::Matcher::new(parsed);
        let query_codes = parsed.codes();
        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let u = |f| doc.get_first(f).and_then(|v| v.as_u64()).unwrap_or(0);
            let text = doc
                .get_first(fields.text)
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let lang = doc
                .get_first(fields.lang)
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let codes: Vec<String> = doc
                .get_all(fields.codes)
                .filter_map(|v| v.as_str())
                .filter(|c| query_codes.iter().any(|q| q == c))
                .map(str::to_owned)
                .collect();
            let mut pm = matcher.page(text, lang.as_deref(), req.snippet_chars);
            // The page's own text matched no better than a prefix or a
            // fuzzy guess: a clear match in its AI text explains the hit.
            //
            // A figure's description also explains the hit when it holds
            // query words the page's text does not ("what does the
            // snowflake mean" on a legend page that only says "the"): the
            // viewer then highlights the figure.
            let mut ai = None;
            if req.ai_text
                && codes.is_empty()
                && let Some((m, origin)) =
                    ai_match(&doc, fields, &mut matcher, req.snippet_chars, req.ai_review)
            {
                let better = pm.best.is_none_or(|b| b >= MatchKind::Prefix)
                    && pm.best.is_none_or(|b| m.best.is_some_and(|a| a < b));
                let figure = origin.figure.is_some()
                    && m.best.is_some_and(|a| a < MatchKind::Prefix)
                    && adds_words(&m.snippet, &pm.snippet);
                if better || figure {
                    pm = m;
                    ai = Some(origin);
                }
            }
            // `Code` only when the page's indexed codes hold a query code;
            // the highlighter may still mark a code-shaped word (`FOS` on a
            // born-digital page), which then matched as text.
            let source = match pm.best {
                _ if !codes.is_empty() => MatchKind::Code,
                _ if ai.is_some() => MatchKind::Ai,
                Some(MatchKind::Code) | None => MatchKind::Text,
                Some(kind) => kind,
            };
            hits.push(Hit {
                document_id: i64::try_from(u(fields.doc)).unwrap_or(0),
                page_no: i64::try_from(u(fields.page)).unwrap_or(0),
                space_id: i64::try_from(u(fields.space)).unwrap_or(0),
                device_ids: doc
                    .get_all(fields.device)
                    .filter_map(|v| v.as_u64())
                    .filter_map(|v| i64::try_from(v).ok())
                    .collect(),
                lang,
                score,
                snippet: pm.snippet,
                codes,
                source,
                ai,
            });
        }
        // Deterministic order for equal scores.
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.document_id.cmp(&b.document_id))
                .then(a.page_no.cmp(&b.page_no))
        });
        Ok(SearchResults {
            total,
            hits,
            hidden_other_languages,
        })
    }

    /// The underlying Tantivy index (tests, diagnostics).
    pub fn index(&self) -> &Index {
        &self.inner.index
    }
}

/// The best-matching piece of a page's AI text (stored `ai` values with
/// their `ai_kind`; with `review`, then the editors' `air` values too): its
/// snippet and where it is. Ties go to the earlier piece (summaries come
/// before keywords, questions and outline titles; text readers may see
/// before review text).
fn ai_match(
    doc: &TantivyDocument,
    fields: &Fields,
    matcher: &mut snippet::Matcher,
    chars: usize,
    review: bool,
) -> Option<(snippet::PageMatch, AiOrigin)> {
    let mut best: Option<(snippet::PageMatch, AiOrigin)> = None;
    let sets: &[(tantivy::schema::Field, tantivy::schema::Field)] = if review {
        &[(fields.ai, fields.ai_kind), (fields.air, fields.air_kind)]
    } else {
        &[(fields.ai, fields.ai_kind)]
    };
    for &(values, kinds) in sets {
        ai_match_in(doc, values, kinds, matcher, chars, &mut best);
    }
    best
}

/// [`ai_match`] over one pair of stored fields, improving `best`.
fn ai_match_in(
    doc: &TantivyDocument,
    values: tantivy::schema::Field,
    kinds: tantivy::schema::Field,
    matcher: &mut snippet::Matcher,
    chars: usize,
    best: &mut Option<(snippet::PageMatch, AiOrigin)>,
) {
    let kinds: Vec<&str> = doc.get_all(kinds).filter_map(|v| v.as_str()).collect();
    for (i, v) in doc.get_all(values).enumerate() {
        let Some(text) = v.as_str() else { continue };
        let (kind, rest) = kinds
            .get(i)
            .and_then(|k| k.split_once(':'))
            .unwrap_or(("summary", ""));
        let (lang, figure) = match rest.split_once(':') {
            Some((lang, id)) => (lang, id.parse::<i64>().ok()),
            None => (rest, None),
        };
        let m = matcher.page(text, Some(lang).filter(|l| !l.is_empty()), chars);
        let Some(kind_found) = m.best else { continue };
        // The best match kind wins, then the value with the most
        // highlighted words (a question that repeats the query over a
        // summary that shares one word with it).
        let better = best.as_ref().is_none_or(|(b, _)| match b.best {
            None => true,
            Some(bb) => {
                kind_found < bb
                    || (kind_found == bb && m.snippet.highlights.len() > b.snippet.highlights.len())
            }
        });
        if better {
            *best = Some((
                m,
                AiOrigin {
                    kind: kind.to_owned(),
                    lang: lang.to_owned(),
                    figure,
                },
            ));
        }
    }
}

/// The highlighted words of a snippet, lower-cased.
fn highlighted(s: &Snippet) -> std::collections::HashSet<String> {
    let chars: Vec<char> = s.text.chars().collect();
    s.highlights
        .iter()
        .filter_map(|&[a, b]| chars.get(a..b))
        .map(|w| w.iter().collect::<String>().to_lowercase())
        .collect()
}

/// Function and question words of EN/DE/FR/IT/NL (lower-case) that never
/// make a figure's description a better explanation of a hit than the
/// page's own text ("what does the snowflake mean": only "snowflake"
/// counts).
const FILLER_WORDS: &[&str] = &[
    // English
    "a",
    "an",
    "the",
    "and",
    "or",
    "of",
    "to",
    "in",
    "on",
    "at",
    "by",
    "for",
    "with",
    "from",
    "is",
    "are",
    "be",
    "it",
    "its",
    "this",
    "that",
    "these",
    "those",
    "what",
    "which",
    "who",
    "how",
    "why",
    "when",
    "where",
    "does",
    "do",
    "did",
    "mean",
    "means",
    "my",
    "your",
    "i",
    "can",
    "should",
    "there",
    // German
    "der",
    "die",
    "das",
    "den",
    "dem",
    "des",
    "ein",
    "eine",
    "einen",
    "einem",
    "einer",
    "und",
    "oder",
    "ist",
    "sind",
    "was",
    "wie",
    "wo",
    "warum",
    "wann",
    "bedeutet",
    "mit",
    "von",
    "zu",
    "im",
    "am",
    "auf",
    "für",
    "mein",
    "meine",
    // French
    "le",
    "la",
    "les",
    "un",
    "une",
    "des",
    "du",
    "de",
    "et",
    "ou",
    "est",
    "que",
    "quoi",
    "qui",
    "signifie",
    "veut",
    "dire",
    "pour",
    "avec",
    "sur",
    "dans",
    "mon",
    "ma",
    // Italian
    "il",
    "lo",
    "gli",
    "di",
    "del",
    "della",
    "che",
    "cosa",
    "significa",
    "è",
    "con",
    "per",
    "su",
    "mio",
    "mia",
    // Dutch
    "de",
    "het",
    "een",
    "en",
    "of",
    "wat",
    "is",
    "betekent",
    "van",
    "met",
    "voor",
    "op",
    "mijn",
];

/// Whether `ai` highlights a word that `page` does not and that carries
/// meaning (not a function or question word, see [`FILLER_WORDS`]).
fn adds_words(ai: &Snippet, page: &Snippet) -> bool {
    let page = highlighted(page);
    highlighted(ai)
        .iter()
        .any(|w| !page.contains(w) && !FILLER_WORDS.contains(&w.as_str()))
}

fn indexer_loop(weak: &std::sync::Weak<Inner>) {
    let mut failures = 0u32;
    loop {
        let Some(inner) = weak.upgrade() else { return };
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let search = Search { inner };
        let busy = match search.step() {
            Ok(n) => {
                failures = 0;
                n >= BATCH
            }
            Err(e) => {
                failures = failures.saturating_add(1);
                tracing::error!("search indexing failed: {e}");
                false
            }
        };
        if busy {
            continue;
        }
        let wait = POLL * failures.clamp(1, 30);
        let inner = &search.inner;
        let mut woken = lock(&inner.wake);
        if !*woken {
            woken = inner
                .cond
                .wait_timeout(woken, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        let notified = std::mem::replace(&mut *woken, false);
        drop(woken);
        if notified && !inner.stop.load(Ordering::SeqCst) {
            std::thread::sleep(DEBOUNCE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A figure's snippet replaces the page's only when it
    /// highlights a meaningful word the page's snippet lacks.
    #[test]
    fn a_figure_snippet_must_add_a_meaningful_word() {
        let snip = |text: &str, words: &[&str]| Snippet {
            text: text.to_owned(),
            highlights: words
                .iter()
                .map(|w| {
                    let at = text.find(w).unwrap();
                    let a = text[..at].chars().count();
                    [a, a + w.chars().count()]
                })
                .collect(),
        };
        let page = snip("Clean the filter every month.", &["filter"]);
        // Only function words are new: the page keeps its snippet.
        assert!(!adds_words(
            &snip("The filter of the pump.", &["The", "filter"]),
            &page
        ));
        assert!(!adds_words(
            &snip(
                "What does it mean? A filter.",
                &["What", "does", "mean", "filter"]
            ),
            &page
        ));
        assert!(!adds_words(
            &snip("Le filtre de la pompe.", &["Le", "de", "la"]),
            &page
        ));
        // A meaningful word is new: the figure explains the hit.
        assert!(adds_words(
            &snip("A snowflake: super freeze.", &["snowflake"]),
            &page
        ));
        assert!(adds_words(
            &snip("The filter and the pump.", &["the", "pump"]),
            &page
        ));
    }

    #[test]
    fn index_dir_is_versioned() {
        let dir = index_dir(Path::new("/data"));
        assert_eq!(dir, PathBuf::from(format!("/data/index/v{SCHEMA_VERSION}")));
    }

    /// A fallback to memory consumes queued changes, so the complete disk
    /// index must not be trusted on the next start.
    #[test]
    fn fallback_marks_the_disk_index_for_a_rebuild() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(tmp.path()).unwrap();
        let corpus = fixtures::insert_corpus(&db.connect().unwrap());
        let disk = Search::open(tmp.path(), db.clone()).unwrap();
        disk.sync().unwrap();
        drop(disk);
        assert!(marker_ok(&index_dir(tmp.path())));

        // A change arrives and an in-memory fallback indexes it.
        fixtures::add_page(
            &db.connect().unwrap(),
            corpus.coffee_doc,
            3,
            "Milchschaum: Düse reinigen.",
            "de",
            false,
        );
        let why = SearchError::Io(std::io::Error::other("simulated"));
        let ram = Search::fall_back_to_ram(tmp.path(), db.clone(), &why).unwrap();
        assert!(ram.inner.dir.is_none());
        ram.sync().unwrap();
        assert_eq!(search_queue::len(&db.connect().unwrap()).unwrap(), 0);
        drop(ram);

        // The disk index missed that change: it is rebuilt and finds it.
        assert!(!marker_ok(&index_dir(tmp.path())));
        let disk = Search::open(tmp.path(), db).unwrap();
        assert!(disk.is_rebuilding());
        disk.sync().unwrap();
        let hits = disk
            .search(&SearchRequest::new("Milchschaum"))
            .unwrap()
            .hits;
        assert_eq!(
            (hits[0].document_id, hits[0].page_no),
            (corpus.coffee_doc, 3)
        );
    }

    /// An index of some older schema in `dir` with a live writer (as an
    /// older server running on it would hold).
    fn foreign_writer(dir: &Path) -> IndexWriter {
        std::fs::create_dir_all(dir).unwrap();
        let mut b = tantivy::schema::Schema::builder();
        b.add_text_field("t", tantivy::schema::TEXT);
        let index = Index::create_in_dir(dir, b.build()).unwrap();
        index.writer_with_num_threads(1, 15_000_000).unwrap()
    }

    #[test]
    fn stale_versions_are_pruned_only_under_the_lock_and_never_when_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(tmp.path()).unwrap();
        let root = tmp.path().join(INDEX_DIR);
        let (old_free, old_busy) = (root.join("v0"), root.join("v1000"));
        std::fs::create_dir_all(&old_free).unwrap();
        std::fs::write(old_free.join("segment"), b"x").unwrap();
        let busy_writer = foreign_writer(&old_busy);

        // Another process owns the current index: a refused open deletes nothing.
        let owner = Search::open(tmp.path(), db.clone()).unwrap();
        // (the owner pruned the free stale dir, but kept the busy one)
        assert!(!old_free.exists());
        assert!(old_busy.exists());
        std::fs::create_dir_all(&old_free).unwrap();
        assert!(matches!(
            Search::open(tmp.path(), db.clone()),
            Err(SearchError::Locked)
        ));
        assert!(old_free.exists(), "a refused open must not prune");
        assert!(old_busy.exists());
        drop(owner);

        // Lock acquired: the free one goes, the one in use stays.
        let s = Search::open(tmp.path(), db.clone()).unwrap();
        assert!(!old_free.exists());
        assert!(old_busy.exists(), "an index in use is never removed");
        drop(s);
        drop(busy_writer);
        let s = Search::open(tmp.path(), db).unwrap();
        assert!(!old_busy.exists());
        drop(s);
    }

    #[test]
    fn finds_stale_versions_only() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(stale_index_dirs(tmp.path()).unwrap().is_empty());
        let root = tmp.path().join(INDEX_DIR);
        std::fs::create_dir_all(index_dir(tmp.path())).unwrap();
        std::fs::create_dir_all(root.join("v0")).unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("v99"), b"a file, not a dir").unwrap();
        assert_eq!(stale_index_dirs(tmp.path()).unwrap(), vec![root.join("v0")]);
    }
}
