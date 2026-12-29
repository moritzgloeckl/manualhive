//! The watch folder: files dropped into it are imported once they stop
//! changing, then moved to `processed/` (imported, or already in the
//! library) or `failed/` (with a `.reason.txt` file next to them).
//!
//! The folder is polled, never watched with inotify: polling works on NAS
//! and SMB/NFS mounts and costs one directory listing per interval. A file
//! is imported on the poll where its size and modification time have been
//! the same on two polls in a row, so a slow copy is never read half
//! written. The subfolder a file sits in ("Dishwasher/manual.pdf") becomes
//! a device suggestion in the Inbox.
//!
//! Restarts are safe: the file is moved only after its document is stored,
//! and storing the same content again finds the existing document (content
//! dedupe), so a restart between the two steps never creates a duplicate.

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use manualhive_core::Config;
use manualhive_core::store::{FileKind, clean_filename};
use manualhive_db::documents::{ImportOrigin, Provenance};
use manualhive_db::import_sources::{self, Counts, WATCH};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;

use crate::AppState;
use crate::api::documents::store_document_from;
use crate::api::{ApiError, db};
use crate::store::Upload;
use rustix::fs::FileType;

use super::safe_fs;

/// Default seconds between polls.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);
const MIN_INTERVAL_SECS: u64 = 2;
const MAX_INTERVAL_SECS: u64 = 3600;
/// Polls in a row a file must look the same on before it is imported.
pub const STABLE_POLLS: u32 = 2;
/// Most files imported per poll (the rest wait for the next one).
const MAX_PER_POLL: usize = 50;
/// Most files looked at per poll, and how deep.
const MAX_FILES: usize = 5000;
const MAX_DEPTH: usize = 6;
/// Subfolders for handled files.
pub const PROCESSED: &str = "processed";
pub const FAILED: &str = "failed";

/// What earlier polls saw (in memory; a restart starts over, which only
/// delays imports by a poll).
#[derive(Debug, Default)]
pub struct Tracker {
    root: Option<PathBuf>,
    /// Relative path → (size, mtime, polls it has looked the same).
    seen: HashMap<PathBuf, (u64, Option<SystemTime>, u32)>,
    /// Handled but could not be moved away: never imported again while
    /// unchanged; the move is retried on every poll.
    stuck: HashMap<PathBuf, Stuck>,
}

/// A handled file that could not be moved to `processed/` or `failed/`.
#[derive(Debug, Clone)]
struct Stuck {
    size: u64,
    mtime: Option<SystemTime>,
    id: (u64, u64),
    bucket: &'static str,
    reason: Option<String>,
    /// Why the last move failed.
    problem: String,
}

/// What a poll did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PollReport {
    /// `false`: the watch folder is switched off.
    pub ran: bool,
    #[serde(flatten)]
    pub counts: Counts,
    /// Files seen but still changing (or not yet confirmed stable).
    pub waiting: usize,
    /// Symbolic links seen (never followed, never imported).
    pub links: usize,
    /// Handled files that could not be moved away (not imported again).
    pub stuck: usize,
    pub error: Option<String>,
    #[serde(skip)]
    pub next_poll: Duration,
}

/// Where the watch folder is, and who decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WatchDir {
    pub path: PathBuf,
    /// `env` (`MANUALHIVE_WATCH_DIR`), `setting` (admin) or `default`.
    pub from: &'static str,
}

/// The effective watch folder for `config` (the stored settings).
pub fn effective_dir(cfg: &Config, settings: &Map<String, Value>) -> WatchDir {
    if let Some(p) = &cfg.watch_dir {
        return WatchDir {
            path: p.clone(),
            from: "env",
        };
    }
    match settings.get("dir").and_then(Value::as_str) {
        Some(d) if !d.trim().is_empty() => WatchDir {
            path: PathBuf::from(d.trim()),
            from: "setting",
        },
        _ => WatchDir {
            path: cfg.default_watch_dir(),
            from: "default",
        },
    }
}

/// Seconds between polls from the settings.
pub fn interval(settings: &Map<String, Value>) -> Duration {
    settings
        .get("interval_secs")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_INTERVAL, Duration::from_secs)
}

/// Checks a folder an admin names: absolute, an existing directory, and
/// not the data directory, one of its parents or anything inside it except
/// the default watch folder (the server moves files out of the watch
/// folder, so it must never point at the library's own files).
pub fn validate_dir(cfg: &Config, raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw.trim());
    if !p.is_absolute() {
        return Err("enter a full folder path, e.g. /mnt/scans".into());
    }
    let canon = std::fs::canonicalize(&p).map_err(|_| format!("{} does not exist", p.display()))?;
    if !canon.is_dir() {
        return Err(format!("{} is not a folder", p.display()));
    }
    let data = std::fs::canonicalize(&cfg.data_dir).unwrap_or_else(|_| cfg.data_dir.clone());
    if data.starts_with(&canon) {
        return Err("the watch folder must not contain Manual Hive's data folder".into());
    }
    if canon.starts_with(&data) {
        let drop = data.join(manualhive_core::config::WATCH_DIR);
        if !canon.starts_with(&drop) {
            return Err("the watch folder must not be inside Manual Hive's data folder".into());
        }
    }
    Ok(p)
}

/// Checks and normalises the watch folder settings (`dir`,
/// `interval_secs`; unknown keys are refused).
pub fn validate_config(
    cfg: &Config,
    raw: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (k, v) in raw {
        match k.as_str() {
            "dir" => match v {
                Value::Null => {}
                Value::String(s) if s.trim().is_empty() => {}
                Value::String(s) => {
                    if cfg.watch_dir.is_some() {
                        return Err(
                            "the watch folder is set by MANUALHIVE_WATCH_DIR and cannot be changed here"
                                .into(),
                        );
                    }
                    let p = validate_dir(cfg, s)?;
                    out.insert("dir".into(), Value::String(p.display().to_string()));
                }
                _ => return Err("dir must be text".into()),
            },
            "interval_secs" => {
                let n = v
                    .as_u64()
                    .filter(|n| (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(n))
                    .ok_or_else(|| {
                        format!(
                            "interval_secs must be a number from {MIN_INTERVAL_SECS} to {MAX_INTERVAL_SECS}"
                        )
                    })?;
                out.insert("interval_secs".into(), Value::from(n));
            }
            other => return Err(format!("unknown setting {other:?} for the watch folder")),
        }
    }
    Ok(out)
}

/// Names that are skipped and left alone: hidden files and the temporary
/// files of copy tools and editors (the finished file gets its real name).
fn skipped(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.starts_with('~')
        || [
            ".part",
            ".partial",
            ".tmp",
            ".crdownload",
            ".download",
            ".swp",
            ".filepart",
        ]
        .iter()
        .any(|s| lower.ends_with(s))
        || matches!(lower.as_str(), "thumbs.db" | "desktop.ini")
        || lower.ends_with(".reason.txt")
}

struct Found {
    rel: PathBuf,
    size: u64,
    mtime: Option<SystemTime>,
    /// (device, inode): the file the import opens must be this one.
    id: (u64, u64),
}

/// What a scan found: files, and symbolic links that were skipped.
#[derive(Default)]
struct Scan {
    files: Vec<Found>,
    links: Vec<PathBuf>,
}

/// Lists the files under `root` (never following links: every folder is
/// opened from its parent with `O_NOFOLLOW`; `processed/` and `failed/`
/// are skipped).
fn scan(root: &Path) -> io::Result<Scan> {
    fn walk(dir: &OwnedFd, rel: &Path, depth: usize, out: &mut Scan) -> io::Result<()> {
        for (name, st) in safe_fs::list(dir)? {
            if out.files.len() >= MAX_FILES {
                return Ok(());
            }
            if skipped(&name) || (depth == 0 && (name == PROCESSED || name == FAILED)) {
                continue;
            }
            let child = rel.join(&name);
            match FileType::from_raw_mode(st.st_mode) {
                FileType::Symlink => out.links.push(child),
                FileType::Directory if depth + 1 < MAX_DEPTH => {
                    // Gone or swapped for a link since the listing: the
                    // next poll sees what it is now.
                    if let Ok(sub) = safe_fs::open_dir(dir, Path::new(&name), false) {
                        walk(&sub, &child, depth + 1, out)?;
                    }
                }
                FileType::RegularFile => out.files.push(Found {
                    rel: child,
                    size: u64::try_from(st.st_size).unwrap_or(0),
                    mtime: safe_fs::mtime(&st),
                    id: safe_fs::ident(&st),
                }),
                _ => {}
            }
        }
        Ok(())
    }
    let dir = safe_fs::open_root(root)?;
    let mut out = Scan::default();
    walk(&dir, Path::new(""), 0, &mut out)?;
    out.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    out.links.sort();
    Ok(out)
}

/// `a/b/c.pdf` with forward slashes.
fn display_rel(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The device suggestion: the top-level subfolder's name.
fn device_hint(rel: &Path) -> Option<String> {
    let mut parts = rel.components();
    let first = parts.next()?;
    parts.next()?; // the file itself is not a hint
    match first {
        Component::Normal(s) => s
            .to_str()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// Moves a handled file to `processed/` or `failed/` (keeping its
/// subfolders, never following links or replacing files); for failures a
/// `<name>.reason.txt` explains why.
/// `Ok(None)`: the file is gone or was replaced since it was scanned, and
/// is left alone.
fn move_away(
    root: &Path,
    rel: &Path,
    bucket: &str,
    reason: Option<&str>,
    id: (u64, u64),
) -> io::Result<Option<PathBuf>> {
    let dir = safe_fs::open_root(root)?;
    let note = reason.map(|why| {
        format!(
            "Manual Hive could not import {}:\n{why}\n",
            display_rel(rel)
        )
    });
    safe_fs::move_into(&dir, rel, bucket, note.as_deref(), id)
}

enum Outcome {
    Imported(i64),
    Duplicate(i64),
    Failed(String),
    /// The file changed while it was read: try again later.
    Changed,
}

fn unsupported() -> String {
    "not a PDF, JPEG, PNG, WebP or TIFF file".into()
}

/// Opens a scanned file without following links and checks it is still
/// the regular file the scan saw.
fn open_scanned(root: &Path, rel: &Path, id: (u64, u64)) -> io::Result<Option<std::fs::File>> {
    let dir = safe_fs::open_root(root)?;
    let file = match safe_fs::open_file(&dir, rel) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let st = rustix::fs::fstat(&file)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || safe_fs::ident(&st) != id {
        return Ok(None);
    }
    Ok(Some(file))
}

async fn import_file(
    state: &AppState,
    root: &Path,
    rel: &Path,
    size: u64,
    mtime: Option<SystemTime>,
    id: (u64, u64),
) -> Result<Outcome, ApiError> {
    let limit = state.config.max_upload_bytes;
    if size == 0 {
        return Ok(Outcome::Failed("the file is empty".into()));
    }
    if size > limit {
        return Ok(Outcome::Failed(format!(
            "the file is larger than the upload limit of {} MiB",
            limit / (1024 * 1024)
        )));
    }
    let (r, rl) = (root.to_path_buf(), rel.to_path_buf());
    let opened = tokio::task::spawn_blocking(move || open_scanned(&r, &rl, id))
        .await
        .map_err(ApiError::internal)?;
    let mut file = match opened {
        Ok(Some(f)) => tokio::fs::File::from_std(f),
        // Gone, or replaced since the scan: look again next poll.
        Ok(None) => return Ok(Outcome::Changed),
        Err(e) => return Ok(Outcome::Failed(format!("cannot read the file: {e}"))),
    };
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match file.read(&mut buf).await {
            Ok(n) => n,
            Err(e) => return Ok(Outcome::Failed(format!("cannot read the file: {e}"))),
        };
        if n == 0 {
            break;
        }
        if up.size() + n as u64 > limit {
            return Ok(Outcome::Changed);
        }
        up.write(&buf[..n]).await.map_err(ApiError::internal)?;
        if up.early_kind() == Some(None) {
            return Ok(Outcome::Failed(unsupported()));
        }
    }
    // Still the file the polls saw (asked of the open handle)?
    let now = rustix::fs::fstat(&file).ok();
    drop(file);
    if up.size() != size
        || now
            .as_ref()
            .map(|st| (u64::try_from(st.st_size).unwrap_or(0), safe_fs::mtime(st)))
            != Some((size, mtime))
    {
        return Ok(Outcome::Changed);
    }
    let received = up.finish().await.map_err(ApiError::internal)?;
    let Some(kind): Option<FileKind> = received.kind else {
        return Ok(Outcome::Failed(unsupported()));
    };
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let origin = ImportOrigin {
        source: WATCH.into(),
        detail: format!("Watch folder: {}", display_rel(rel)),
        device_hint: device_hint(rel),
    };
    let (doc, created) = store_document_from(
        state,
        received,
        kind,
        clean_filename(&name, "scan"),
        Provenance::default(),
        Some(origin),
        "watch folder",
        crate::api::documents::Placement::background(),
    )
    .await?;
    Ok(if created {
        Outcome::Imported(doc.id)
    } else {
        Outcome::Duplicate(doc.id)
    })
}

/// One poll of the watch folder now.
pub async fn poll(state: &AppState) -> Result<PollReport, ApiError> {
    let mut tracker = state.sources.inner.watch.lock().await;
    let row = db(state, |conn| Ok(import_sources::get(conn, WATCH)?)).await?;
    let next_poll = interval(&row.config);
    if !row.enabled {
        return Ok(PollReport {
            next_poll,
            ..PollReport::default()
        });
    }
    let dir = effective_dir(&state.config, &row.config);
    let root = dir.path.clone();
    // A (re)started watcher: sweep notes a crash left half-placed.
    // The tracker lock is held, so no move is running.
    let fresh = tracker.root.as_ref() != Some(&root);
    if fresh {
        *tracker = Tracker {
            root: Some(root.clone()),
            ..Tracker::default()
        };
    }
    let mut report = PollReport {
        ran: true,
        next_poll,
        ..PollReport::default()
    };
    let scan_root = root.clone();
    let create = dir.from == "default";
    let found = tokio::task::spawn_blocking(move || {
        if create {
            std::fs::create_dir_all(&scan_root)?;
        }
        if !scan_root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("the watch folder {} does not exist", scan_root.display()),
            ));
        }
        if fresh && let Ok(dir) = safe_fs::open_root(&scan_root) {
            for bucket in [PROCESSED, FAILED] {
                match safe_fs::sweep_temp_notes(&dir, bucket) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(bucket, removed = n, "removed stale temporary notes"),
                    Err(e) => tracing::warn!(bucket, "cannot sweep temporary notes: {e}"),
                }
            }
        }
        scan(&scan_root)
    })
    .await
    .map_err(ApiError::internal)?;
    let Scan {
        files: found,
        links,
    } = match found {
        Ok(f) => f,
        Err(e) => {
            let msg = if e.kind() == io::ErrorKind::NotFound {
                e.to_string()
            } else {
                format!("cannot read the watch folder {}: {e}", root.display())
            };
            report.error = Some(msg.clone());
            let now = manualhive_db::now_ms();
            db(state, move |conn| {
                Ok(import_sources::record_poll(conn, WATCH, now, Some(&msg))?)
            })
            .await?;
            return Ok(report);
        }
    };

    // Which files have stopped changing?
    let mut ready = Vec::new();
    let mut seen = HashMap::with_capacity(found.len());
    // Stuck files still there and unchanged: only their move is retried.
    // Changed or vanished ones drop out (a changed file is a new file).
    let old_stuck = std::mem::take(&mut tracker.stuck);
    let mut retry = Vec::new();
    for f in found {
        if let Some(st) = old_stuck.get(&f.rel)
            && st.size == f.size
            && st.mtime == f.mtime
            && st.id == f.id
        {
            retry.push((f.rel, st.clone()));
            continue;
        }
        let polls = match tracker.seen.get(&f.rel) {
            Some(&(size, mtime, n)) if size == f.size && mtime == f.mtime => n + 1,
            _ => 1,
        };
        if polls >= STABLE_POLLS && ready.len() < MAX_PER_POLL {
            ready.push((f.rel.clone(), f.size, f.mtime, f.id));
        } else {
            report.waiting += 1;
        }
        seen.insert(f.rel, (f.size, f.mtime, polls));
    }
    tracker.seen = seen;

    let mut errors: Vec<String> = Vec::new();
    // The latest reason a move failed (shown while files are stuck).
    let mut move_problem: Option<String> = None;
    if !retry.is_empty() {
        let r = root.clone();
        let results = tokio::task::spawn_blocking(move || {
            retry
                .into_iter()
                .map(|(rel, st)| {
                    let res = move_away(&r, &rel, st.bucket, st.reason.as_deref(), st.id);
                    (rel, st, res)
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(ApiError::internal)?;
        for (rel, mut st, res) in results {
            match res {
                Ok(Some(to)) => {
                    tracing::info!(file = %display_rel(&rel), to = %display_rel(&to), "watch folder: moved after all");
                }
                Ok(None) => {}
                Err(e) => {
                    st.problem = format!(
                        "could not move {} to {}/: {e}",
                        display_rel(&rel),
                        st.bucket
                    );
                    move_problem = Some(st.problem.clone());
                    tracker.stuck.insert(rel, st);
                }
            }
        }
    }
    for (rel, size, mtime, id) in ready {
        let outcome = match import_file(state, &root, &rel, size, mtime, id).await {
            Ok(o) => o,
            Err(e) => {
                // Storing failed (database, disk): leave the file for the
                // next poll.
                errors.push(format!("{}: {}", display_rel(&rel), e.message));
                continue;
            }
        };
        let (bucket, reason) = match &outcome {
            Outcome::Changed => {
                tracker.seen.remove(&rel);
                report.waiting += 1;
                continue;
            }
            Outcome::Imported(id) => {
                report.counts.imported += 1;
                tracing::info!(document = id, file = %display_rel(&rel), "watch folder: imported");
                (PROCESSED, None)
            }
            Outcome::Duplicate(id) => {
                report.counts.duplicates += 1;
                tracing::info!(document = id, file = %display_rel(&rel), "watch folder: already in the library");
                (PROCESSED, None)
            }
            Outcome::Failed(why) => {
                report.counts.failed += 1;
                tracing::info!(file = %display_rel(&rel), "watch folder: not imported: {why}");
                (FAILED, Some(why.clone()))
            }
        };
        let (r, rl, why) = (root.clone(), rel.clone(), reason.clone());
        let moved =
            tokio::task::spawn_blocking(move || move_away(&r, &rl, bucket, why.as_deref(), id))
                .await
                .map_err(ApiError::internal)?;
        tracker.seen.remove(&rel);
        if let Err(e) = moved {
            let problem = format!("could not move {} to {bucket}/: {e}", display_rel(&rel));
            move_problem = Some(problem.clone());
            tracker.stuck.insert(
                rel,
                Stuck {
                    size,
                    mtime,
                    id,
                    bucket,
                    reason,
                    problem,
                },
            );
        }
    }
    report.stuck = tracker.stuck.len();
    if let Some(problem) = move_problem.or_else(|| {
        tracker
            .stuck
            .iter()
            .min_by(|a, b| a.0.cmp(b.0))
            .map(|(_, st)| st.problem.clone())
    }) {
        let n = tracker.stuck.len();
        let (files, it) = if n == 1 {
            ("1 file".to_owned(), "it")
        } else {
            (format!("{n} files"), "they")
        };
        errors.push(format!(
            "{files} could not be moved out of the watch folder; not imported again until {it} can be moved (latest: {problem})"
        ));
    }
    report.links = links.len();
    if let Some(first) = links.first() {
        let more = match links.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        errors.push(format!(
            "skipped the symbolic link {}{more}: links are never followed; copy or move the file itself into the folder",
            display_rel(first)
        ));
    }
    report.error = errors.first().cloned();
    let (counts, error) = (report.counts, report.error.clone());
    let now = manualhive_db::now_ms();
    db(state, move |conn| {
        import_sources::add_counts(conn, WATCH, counts, now)?;
        Ok(import_sources::record_poll(
            conn,
            WATCH,
            now,
            error.as_deref(),
        )?)
    })
    .await?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_and_names() {
        assert_eq!(
            device_hint(Path::new("Dishwasher/manual.pdf")).as_deref(),
            Some("Dishwasher")
        );
        assert_eq!(device_hint(Path::new("manual.pdf")), None);
        assert_eq!(display_rel(Path::new("a/b/c.pdf")), "a/b/c.pdf");
        for s in [
            "x.pdf.part",
            ".hidden.pdf",
            "~$doc.pdf",
            "Thumbs.db",
            "a.crdownload",
        ] {
            assert!(skipped(s), "{s}");
        }
        assert!(!skipped("manual.pdf"));
    }

    #[test]
    fn imports_open_only_the_file_the_scan_saw() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("w");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.pdf"), b"%PDF-secret").unwrap();
        std::fs::write(root.join("a.pdf"), b"%PDF-a").unwrap();
        std::fs::write(root.join("sub/b.pdf"), b"%PDF-b").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.pdf"), root.join("l.pdf")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linkdir")).unwrap();
        // The scan holds each folder open while it lists it: a folder
        // swapped for a link mid-scan cannot lead it outside.
        let found = scan(&root).unwrap();
        assert_eq!(
            found.links,
            [PathBuf::from("l.pdf"), PathBuf::from("linkdir")]
        );
        assert!(found.files.iter().all(|f| !f.rel.starts_with("linkdir")));
        assert_eq!(found.files.len(), 2);
        let id = |name: &str| {
            found
                .files
                .iter()
                .find(|f| f.rel == Path::new(name))
                .unwrap()
                .id
        };
        let (a, b) = (id("a.pdf"), id("sub/b.pdf"));
        assert!(
            open_scanned(&root, Path::new("a.pdf"), a)
                .unwrap()
                .is_some()
        );
        // Replaced by another file since the scan: not read.
        // (Written before the old one goes, so it gets another inode.)
        std::fs::write(root.join("x"), b"%PDF-other").unwrap();
        std::fs::rename(root.join("x"), root.join("a.pdf")).unwrap();
        assert!(
            open_scanned(&root, Path::new("a.pdf"), a)
                .unwrap()
                .is_none()
        );
        // Replaced by a link, or its folder by a linked folder: refused.
        std::fs::remove_file(root.join("a.pdf")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.pdf"), root.join("a.pdf")).unwrap();
        assert!(open_scanned(&root, Path::new("a.pdf"), a).is_err());
        std::fs::rename(root.join("sub"), root.join("sub-old")).unwrap();
        std::fs::rename(outside.join("secret.pdf"), outside.join("b.pdf")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        assert!(open_scanned(&root, Path::new("sub/b.pdf"), b).is_err());
    }

    #[test]
    fn admin_folders_never_point_into_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("store")).unwrap();
        std::fs::create_dir_all(data.join("inbox-drop/sub")).unwrap();
        let scans = dir.path().join("scans");
        std::fs::create_dir_all(&scans).unwrap();
        let cfg = Config {
            data_dir: data.clone(),
            ..Config::default()
        };
        let s = |p: &Path| p.display().to_string();
        assert!(validate_dir(&cfg, &s(&scans)).is_ok());
        assert!(validate_dir(&cfg, &s(&data.join("inbox-drop/sub"))).is_ok());
        for bad in [
            data.clone(),
            data.join("store"),
            dir.path().to_path_buf(),
            PathBuf::from("/"),
            dir.path().join("missing"),
        ] {
            assert!(validate_dir(&cfg, &s(&bad)).is_err(), "{}", bad.display());
        }
        assert!(validate_dir(&cfg, "relative/path").is_err());
        let env = Config {
            watch_dir: Some(scans.clone()),
            ..cfg.clone()
        };
        let m = serde_json::json!({"dir": s(&scans)});
        assert!(validate_config(&env, m.as_object().unwrap()).is_err());
        assert_eq!(effective_dir(&env, &Map::new()).from, "env");
        assert_eq!(
            effective_dir(&cfg, &Map::new()).path,
            data.join("inbox-drop")
        );
        let bad = serde_json::json!({"interval_secs": 1});
        assert!(validate_config(&cfg, bad.as_object().unwrap()).is_err());
    }
}
