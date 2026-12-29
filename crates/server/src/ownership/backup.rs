//! Backup and restore: one ZIP with a manifest, the database and the store.
//!
//! Layout of a backup (format version 1):
//! - `manifest.json`: format, versions, counts ([`Manifest`]);
//! - `metadata.json`: devices, locations and documents as plain JSON, for
//!   people and other tools (not read by restore);
//! - `manualhive.db`: a consistent snapshot taken with SQLite's online
//!   backup API, so it is safe while the server runs;
//! - `store/sha256/<ab>/<sha256>`: every stored original, device photo,
//!   device attachment (receipt, warranty card, nameplate photo), link
//!   snapshot and nameplate-draft photo the snapshot references (stored
//!   uncompressed: they are PDFs and images). Device icons (`icon_emoji`, `photo_sha256`) are columns of
//!   the database, so restore needs nothing else.
//!
//! Derived data (search index, derived PDFs, thumbnails, mirror, export)
//! is not included; restore rebuilds the search index from the database,
//! the rest is recreated on demand. The AI chunks and vectors of
//! hybrid search are in the database and so in the backup:
//! re-embedding a library costs provider calls and budget, so a restore
//! keeps them. They are used only while the same embedding model is
//! chosen; under another model the pages are embedded again in the
//! background (text search covers them meanwhile). The static export
//! has no vectors: they mean nothing without the model.
//!
//! Restore only writes into an empty (or new) directory and checks every
//! entry: names must match the layout above exactly (so no absolute paths,
//! `..`, symlinks or unexpected files), sizes are capped and must match
//! what the archive declares, and every stored file must hash to its name.

use std::collections::HashSet;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use manualhive_core::config::{DB_FILE, STORE_DIR};
use manualhive_core::store::{is_sha256_hex, path_for};
use manualhive_db::Database;
use manualhive_db::rusqlite::{self, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::Catalog;
use crate::store::{STORE_FILE_MODE, set_mode};

/// Highest uncompressed/compressed size ratio accepted for an entry larger
/// than [`RATIO_MIN_BYTES`] (a ZIP bomb guard; deflate reaches ~1000:1 on
/// zeros, real databases and JSON stay far below 100:1).
pub const MAX_COMPRESSION_RATIO: u64 = 200;
/// Entries up to this size are not ratio-checked.
pub const RATIO_MIN_BYTES: u64 = 1024 * 1024;
/// Free space a restore leaves on top of the archive's declared content
/// (the search index is rebuilt into the same directory).
pub const RESTORE_SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// Creates a new file readable and writable by the owner only.
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// Bytes available to unprivileged users on the file system of `path`
/// (`None` where it cannot be determined).
pub fn available_space(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let st = rustix::fs::statvfs(path).ok()?;
        Some(st.f_bavail.saturating_mul(st.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Rough size of a backup of `data_dir`: the database plus every stored
/// original (PDFs barely compress).
pub fn estimated_size(data_dir: &Path) -> io::Result<u64> {
    fn walk(dir: &Path, total: &mut u64) -> io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(&entry.path(), total)?;
            } else if kind.is_file() {
                *total = total.saturating_add(entry.metadata()?.len());
            }
        }
        Ok(())
    }
    let mut total = match std::fs::metadata(data_dir.join(DB_FILE)) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    walk(&data_dir.join(STORE_DIR), &mut total)?;
    Ok(total)
}

/// `manifest.json` → `format`.
pub const FORMAT: &str = "manualhive-backup";
/// The newest format this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
pub const MANIFEST_ENTRY: &str = "manifest.json";
pub const METADATA_ENTRY: &str = "metadata.json";

/// Restore refuses archives with more entries than this.
pub const MAX_ENTRIES: usize = 1_000_000;
/// Largest `manifest.json` / `metadata.json` read or accepted.
const MAX_JSON_BYTES: u64 = 256 * 1024 * 1024;
/// Largest database accepted.
pub const MAX_DB_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Largest single stored file accepted.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Largest total of declared entry sizes accepted.
pub const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("database: {0}")]
    Db(#[from] manualhive_db::DbError),
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("search index: {0}")]
    Search(#[from] manualhive_search::SearchError),
    #[error("no database at {0}")]
    NoDatabase(PathBuf),
    #[error("{0} already exists; choose another output file")]
    OutputExists(PathBuf),
    #[error(
        "{0} is not empty; restore only writes into an empty or new directory \
         (it never overwrites a library)"
    )]
    TargetNotEmpty(PathBuf),
    #[error("not enough free space: the restore needs {needed} bytes, {available} are available")]
    NoSpace { needed: u64, available: u64 },
    #[error("not a valid Manual Hive backup: {0}")]
    Invalid(String),
}

/// `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub app_version: String,
    pub schema_version: i64,
    /// ms since epoch
    pub created_at: i64,
    pub devices: usize,
    pub documents: usize,
    /// Stored files in the archive.
    pub files: usize,
    /// Documents left out because their file disappeared while the backup
    /// ran (deleted meanwhile); they are not in the archived database either.
    #[serde(default)]
    pub skipped_documents: Vec<String>,
}

/// Outcome of [`create`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupReport {
    pub manifest: Manifest,
    /// Size of the ZIP.
    pub bytes: u64,
}

/// Outcome of [`restore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    pub manifest: Manifest,
    pub devices: usize,
    pub documents: usize,
    pub files: usize,
    /// Pages in the rebuilt search index.
    pub pages: usize,
    /// Every share link and technician pass of the backup is revoked:
    /// the backup may predate a revocation, and the restored copy
    /// may run next to the original.
    pub revoked_links: crate::sharelinks::RestoreRevocation,
    /// Names of the API tokens that work (again): the backup may predate
    /// their revocation. Sessions are all ended.
    pub active_tokens: Vec<String>,
}

/// Writes a backup of the data directory to `out` (which must not exist).
/// Safe while a server uses the directory.
pub fn create(data_dir: &Path, out: &Path) -> Result<BackupReport, BackupError> {
    let db_path = data_dir.join(DB_FILE);
    if !db_path.is_file() {
        return Err(BackupError::NoDatabase(db_path));
    }
    if out.exists() {
        return Err(BackupError::OutputExists(out.to_owned()));
    }
    let out_dir = match out.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_owned(),
        None => PathBuf::from("."),
    };
    std::fs::create_dir_all(&out_dir)?;
    let work = tempfile::Builder::new()
        .prefix(".manualhive-backup-")
        .tempdir_in(&out_dir)?;
    let snapshot = work.path().join(DB_FILE);
    snapshot_db(&db_path, &snapshot)?;

    // What the snapshot references; files deleted since are dropped from it.
    let store = data_dir.join(STORE_DIR);
    let (catalog, attachments, schema_version, skipped) = {
        let conn = Connection::open(&snapshot)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let mut skipped = Vec::new();
        for doc in manualhive_db::documents::all(&conn)? {
            // Link documents have no stored file.
            if doc.kind == manualhive_core::DocKind::File
                && !path_for(&store, &doc.sha256).is_some_and(|p| p.is_file())
            {
                skipped.push(doc.sha256.clone());
            }
        }
        for sha in &skipped {
            conn.execute("DELETE FROM documents WHERE sha256 = ?1", [sha])?;
        }
        // A missing photo file: the device keeps no photo in the backup.
        for d in manualhive_db::devices::all(&conn)? {
            if let Some(sha) = d.photo_sha256
                && !path_for(&store, &sha).is_some_and(|p| p.is_file())
            {
                conn.execute(
                    "UPDATE devices SET photo_sha256 = NULL, photo_mime = NULL WHERE id = ?1",
                    [d.id],
                )?;
            }
        }
        // Receipts and warranty cards whose file is gone are dropped too.
        let mut attachments = Vec::new();
        for a in manualhive_db::warranty::all_attachments(&conn)? {
            if path_for(&store, &a.sha256).is_some_and(|p| p.is_file()) {
                attachments.push(a.sha256);
            } else {
                conn.execute("DELETE FROM device_attachments WHERE id = ?1", [a.id])?;
            }
        }
        // Nameplate drafts keep their photo; a draft whose photo is
        // gone is dropped.
        for d in manualhive_db::nameplates::all(&conn)? {
            if path_for(&store, &d.sha256).is_some_and(|p| p.is_file()) {
                attachments.push(d.sha256);
            } else {
                conn.execute("DELETE FROM nameplate_drafts WHERE id = ?1", [d.id])?;
            }
        }
        // Snapshots of link documents: a missing copy is dropped, the link
        // stays.
        for sha in manualhive_db::links::all_snapshots(&conn)? {
            if path_for(&store, &sha).is_some_and(|p| p.is_file()) {
                attachments.push(sha);
            } else {
                // Through `clear_snapshot`, so the page text (and the
                // restored search) loses the copy's text too.
                let ids: Vec<i64> = conn
                    .prepare("SELECT document_id FROM document_links WHERE snapshot_sha256 = ?1")?
                    .query_map([&sha], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                for id in ids {
                    manualhive_db::links::clear_snapshot(&conn, id)?;
                }
            }
        }
        let catalog = Catalog::load(&conn)?;
        let version = manualhive_db::migrate::current_version(&conn)?;
        conn.execute_batch("PRAGMA journal_mode = DELETE; VACUUM;")?;
        (catalog, attachments, version, skipped)
    };

    let manifest = Manifest {
        format: FORMAT.into(),
        format_version: FORMAT_VERSION,
        app_version: manualhive_core::VERSION.into(),
        schema_version,
        created_at: manualhive_db::now_ms(),
        devices: catalog.devices.len(),
        documents: catalog.documents.len(),
        files: stored_files(&catalog, &attachments).len(),
        skipped_documents: skipped,
    };

    let partial = work.path().join("backup.zip");
    // Owner-only: the database holds password, session and token hashes.
    let file = create_private(&partial)?;
    let mut zip = ZipWriter::new(io::BufWriter::new(file));
    let deflate = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o600);
    zip.start_file(MANIFEST_ENTRY, deflate)?;
    zip.write_all(&serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?)?;
    zip.start_file(METADATA_ENTRY, deflate)?;
    zip.write_all(&metadata_json(&catalog)?)?;
    let db_size = std::fs::metadata(&snapshot)?.len();
    zip.start_file(DB_FILE, deflate.large_file(db_size >= u64::from(u32::MAX)))?;
    io::copy(&mut std::fs::File::open(&snapshot)?, &mut zip)?;
    for sha in stored_files(&catalog, &attachments) {
        let path =
            path_for(&store, sha).ok_or_else(|| BackupError::Invalid(format!("bad hash {sha}")))?;
        let mut f = std::fs::File::open(&path)?;
        let size = f.metadata()?.len();
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(STORE_FILE_MODE)
            .large_file(size >= u64::from(u32::MAX));
        zip.start_file(store_entry(sha), opts)?;
        io::copy(&mut f, &mut zip)?;
    }
    let mut writer = zip.finish()?;
    writer.flush()?;
    let file = writer.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    drop(file);
    // No overwrite: hard-link the finished file into place (fails if `out`
    // appeared meanwhile); fall back to a rename where links are refused.
    match std::fs::hard_link(&partial, out) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(BackupError::OutputExists(out.to_owned()));
        }
        Err(_) => std::fs::rename(&partial, out)?,
    }
    let bytes = std::fs::metadata(out)?.len();
    Ok(BackupReport { manifest, bytes })
}

/// Stored files a backup holds: document originals, device photos, device
/// attachments, link snapshots and nameplate-draft photos (`extra`), each
/// once, in a stable order.
fn stored_files<'a>(catalog: &'a Catalog, extra: &'a [String]) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    catalog
        .documents
        .iter()
        .filter(|d| d.kind == manualhive_core::DocKind::File)
        .map(|d| d.sha256.as_str())
        .chain(
            catalog
                .devices
                .iter()
                .filter_map(|d| d.device.photo_sha256.as_deref()),
        )
        .chain(extra.iter().map(String::as_str))
        .filter(|s| seen.insert(*s))
        .collect()
}

/// `YYYYMMDD-HHMMSS` (UTC) of a Unix time, for backup file names.
pub fn timestamp(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

fn store_entry(sha256: &str) -> String {
    format!("{STORE_DIR}/sha256/{}/{sha256}", &sha256[..2])
}

/// Copies the live database into `dest` with SQLite's online backup API
/// (a consistent snapshot, even while other connections write).
fn snapshot_db(src: &Path, dest: &Path) -> Result<(), BackupError> {
    let src = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    src.busy_timeout(manualhive_db::BUSY_TIMEOUT)?;
    let mut dst = Connection::open(dest)?;
    let backup = rusqlite::backup::Backup::new(&src, &mut dst)?;
    backup.run_to_completion(1024, Duration::from_millis(5), None)?;
    Ok(())
}

#[derive(Serialize)]
struct Metadata<'a> {
    format: &'static str,
    devices: Vec<MetaDevice<'a>>,
    documents: &'a [manualhive_db::documents::Document],
    links: Vec<MetaLink>,
}

#[derive(Serialize)]
struct MetaDevice<'a> {
    #[serde(flatten)]
    device: &'a manualhive_db::devices::Device,
    brand: Option<&'a str>,
    location: Option<String>,
    labels: &'a [String],
}

#[derive(Serialize)]
struct MetaLink {
    device_id: i64,
    document_id: i64,
}

fn metadata_json(c: &Catalog) -> Result<Vec<u8>, BackupError> {
    let m = Metadata {
        format: "manualhive-metadata-1",
        devices: c
            .devices
            .iter()
            .map(|d| MetaDevice {
                device: &d.device,
                brand: d.brand.as_deref(),
                location: d.location_label(),
                labels: &d.labels,
            })
            .collect(),
        documents: &c.documents,
        links: c
            .links
            .iter()
            .map(|&(device_id, document_id)| MetaLink {
                device_id,
                document_id,
            })
            .collect(),
    };
    Ok(serde_json::to_vec_pretty(&m).map_err(io::Error::other)?)
}

/// An archive entry restore accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Manifest,
    Metadata,
    Database,
    Stored(String),
    /// `store/`, `store/sha256/`, `store/sha256/ab/` (ignored).
    Dir,
}

/// Classifies an entry name; `None` for anything outside the layout.
fn classify(name: &str) -> Option<Entry> {
    match name {
        MANIFEST_ENTRY => return Some(Entry::Manifest),
        METADATA_ENTRY => return Some(Entry::Metadata),
        DB_FILE => return Some(Entry::Database),
        "store/" | "store/sha256/" => return Some(Entry::Dir),
        _ => {}
    }
    let rest = name.strip_prefix("store/sha256/")?;
    let (prefix, file) = rest.split_once('/')?;
    let hex2 = |s: &str| s.len() == 2 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !hex2(prefix) {
        return None;
    }
    if file.is_empty() {
        return Some(Entry::Dir);
    }
    (is_sha256_hex(file) && file.starts_with(prefix)).then(|| Entry::Stored(file.to_owned()))
}

/// Restores the backup `zip` into `target`, which must be empty or not
/// exist. On failure, everything written is removed again.
pub fn restore(zip: &Path, target: &Path) -> Result<RestoreReport, BackupError> {
    restore_checked(zip, target, available_space)
}

/// [`restore`] with the free-space probe passed in (tests).
fn restore_checked(
    zip: &Path,
    target: &Path,
    free_space: fn(&Path) -> Option<u64>,
) -> Result<RestoreReport, BackupError> {
    let created = match std::fs::symlink_metadata(target) {
        Ok(m) if m.is_dir() => {
            if std::fs::read_dir(target)?.next().is_some() {
                return Err(BackupError::TargetNotEmpty(target.to_owned()));
            }
            false
        }
        Ok(_) => return Err(BackupError::TargetNotEmpty(target.to_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(target)?;
            true
        }
        Err(e) => return Err(e.into()),
    };
    let result = restore_into(zip, target, free_space);
    if result.is_err() {
        if created {
            let _ = std::fs::remove_dir_all(target);
        } else if let Ok(entries) = std::fs::read_dir(target) {
            for e in entries.flatten() {
                let p = e.path();
                let _ = if e.file_type().is_ok_and(|t| t.is_dir()) {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
            }
        }
    }
    result
}

fn restore_into(
    zip_path: &Path,
    target: &Path,
    free_space: fn(&Path) -> Option<u64>,
) -> Result<RestoreReport, BackupError> {
    let invalid = |m: String| BackupError::Invalid(m);
    let mut archive = ZipArchive::new(io::BufReader::new(std::fs::File::open(zip_path)?))
        .map_err(|e| invalid(format!("cannot read the ZIP ({e})")))?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid(format!("more than {MAX_ENTRIES} entries")));
    }

    // Validate every entry before writing anything.
    let mut manifest_idx = None;
    let mut db_idx = None;
    let mut stored: Vec<(usize, String)> = Vec::new();
    let mut names = HashSet::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let f = archive.by_index_raw(i)?;
        let name = f
            .name()
            .map_err(|e| invalid(format!("entry {i}: bad name ({e})")))?;
        let name = name.into_owned();
        if f.is_symlink() {
            return Err(invalid(format!("{name:?} is a symlink")));
        }
        let entry = classify(&name).ok_or_else(|| invalid(format!("unexpected entry {name:?}")))?;
        if f.enclosed_name().is_none() {
            return Err(invalid(format!("unsafe entry name {name:?}")));
        }
        if !names.insert(name.clone()) {
            return Err(invalid(format!("duplicate entry {name:?}")));
        }
        let size = f.size();
        let limit = match &entry {
            Entry::Manifest | Entry::Metadata => MAX_JSON_BYTES,
            Entry::Database => MAX_DB_BYTES,
            Entry::Stored(_) => MAX_FILE_BYTES,
            Entry::Dir => 0,
        };
        if size > limit || (matches!(entry, Entry::Dir) != f.is_dir()) {
            return Err(invalid(format!(
                "entry {name:?} is too large or of the wrong kind"
            )));
        }
        if size > RATIO_MIN_BYTES && size / f.compressed_size().max(1) > MAX_COMPRESSION_RATIO {
            return Err(invalid(format!(
                "entry {name:?} is compressed more than {MAX_COMPRESSION_RATIO}:1 \
                 (a ZIP bomb?)"
            )));
        }
        total = total.saturating_add(size);
        if total > MAX_TOTAL_BYTES {
            return Err(invalid("the archive is too large".into()));
        }
        match entry {
            Entry::Manifest => manifest_idx = Some(i),
            Entry::Database => db_idx = Some(i),
            Entry::Stored(sha) => stored.push((i, sha)),
            Entry::Metadata | Entry::Dir => {}
        }
    }
    // Everything declared must fit before a byte is written.
    if let Some(free) = free_space(target) {
        let needed = total.saturating_add(RESTORE_SPACE_MARGIN);
        if needed > free {
            return Err(BackupError::NoSpace {
                needed,
                available: free,
            });
        }
    }
    let manifest_idx = manifest_idx.ok_or_else(|| invalid("manifest.json is missing".into()))?;
    let db_idx = db_idx.ok_or_else(|| invalid(format!("{DB_FILE} is missing")))?;

    let manifest: Manifest = {
        let mut buf = Vec::new();
        bounded_copy(
            &mut archive.by_index(manifest_idx)?,
            &mut buf,
            MAX_JSON_BYTES,
        )?;
        serde_json::from_slice(&buf).map_err(|e| invalid(format!("manifest.json: {e}")))?
    };
    if manifest.format != FORMAT {
        return Err(invalid(format!("unknown format {:?}", manifest.format)));
    }
    if manifest.format_version > FORMAT_VERSION {
        return Err(invalid(format!(
            "format version {} is newer than this build supports ({FORMAT_VERSION}); \
             upgrade Manual Hive",
            manifest.format_version
        )));
    }

    // The database, then every stored file (hash-checked).
    let db_path = target.join(DB_FILE);
    extract(&mut archive, db_idx, &db_path, MAX_DB_BYTES, None)?;
    let store = target.join(STORE_DIR);
    for (i, sha) in &stored {
        let dest = path_for(&store, sha).ok_or_else(|| invalid(format!("bad hash {sha}")))?;
        std::fs::create_dir_all(dest.parent().expect("store path has a parent"))?;
        extract(&mut archive, *i, &dest, MAX_FILE_BYTES, Some(sha))?;
    }

    // Check and upgrade the database, then require every document's file.
    {
        let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| invalid(format!("{DB_FILE}: {e}")))?;
        let check: String = conn
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(|e| invalid(format!("{DB_FILE}: {e}")))?;
        if check != "ok" {
            return Err(invalid(format!("{DB_FILE} is damaged: {check}")));
        }
    }
    let db = Database::open(&db_path)?;
    let conn = db.connect()?;
    let docs = manualhive_db::documents::all(&conn)?;
    let missing = docs
        .iter()
        .filter(|d| d.kind == manualhive_core::DocKind::File)
        .filter(|d| !path_for(&store, &d.sha256).is_some_and(|p| p.is_file()))
        .count()
        + manualhive_db::links::all_snapshots(&conn)?
            .iter()
            .filter(|sha| !path_for(&store, sha).is_some_and(|p| p.is_file()))
            .count();
    if missing > 0 {
        return Err(invalid(format!(
            "{missing} documents have no file in the archive"
        )));
    }
    let devices = manualhive_db::devices::all(&conn)?.len();
    let revoked_links = crate::sharelinks::revoke_after_restore(&conn)?;
    manualhive_db::sessions::delete_all(&conn)?;
    let now = manualhive_db::now_ms();
    let active_tokens = manualhive_db::api_tokens::list(&conn)?
        .into_iter()
        .filter(|t| t.revoked_at.is_none() && t.expires_at.is_none_or(|e| e > now))
        .map(|t| t.name)
        .collect();
    drop(conn);

    // A consistent, searchable index: rebuilt from the database.
    let search = manualhive_search::Search::open(target, db)?;
    let pages = search.rebuild()?;
    drop(search);

    Ok(RestoreReport {
        manifest,
        devices,
        documents: docs.len(),
        files: stored.len(),
        pages,
        revoked_links,
        active_tokens,
    })
}

/// Writes entry `i` to `dest` (new file), at most `limit` bytes and exactly
/// the declared size; with `sha256`, the content must hash to it.
fn extract<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    i: usize,
    dest: &Path,
    limit: u64,
    sha256: Option<&str>,
) -> Result<(), BackupError> {
    let mut entry = archive.by_index(i)?;
    let name = entry.name().map(|n| n.into_owned()).unwrap_or_default();
    let declared = entry.size();
    let file = create_private(dest)?;
    let mut out = HashingWriter {
        inner: io::BufWriter::new(file),
        hasher: Sha256::new(),
    };
    let n = bounded_copy(&mut entry, &mut out, limit.min(declared))?;
    if n != declared {
        return Err(BackupError::Invalid(format!(
            "{name:?}: {n} bytes instead of the declared {declared}"
        )));
    }
    let HashingWriter { inner, hasher } = out;
    let file = inner.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    if let Some(expected) = sha256 {
        let got: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if got != expected {
            return Err(BackupError::Invalid(format!(
                "{name:?}: content does not match its hash"
            )));
        }
        // A stored original, like every file in the store: read-only.
        set_mode(dest, STORE_FILE_MODE)?;
    }
    Ok(())
}

/// Copies at most `limit` bytes; more is an error (a ZIP bomb or a lying
/// size field).
fn bounded_copy(r: &mut impl Read, w: &mut impl Write, limit: u64) -> Result<u64, BackupError> {
    let n = io::copy(&mut r.take(limit.saturating_add(1)), w)?;
    if n > limit {
        return Err(BackupError::Invalid(
            "an entry is larger than declared or allowed".into(),
        ));
    }
    Ok(n)
}

struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_backup_layout_is_accepted() {
        let sha = format!("ab{}", "0".repeat(62));
        assert_eq!(classify("manifest.json"), Some(Entry::Manifest));
        assert_eq!(classify("manualhive.db"), Some(Entry::Database));
        assert_eq!(classify("store/sha256/ab/"), Some(Entry::Dir));
        assert_eq!(
            classify(&format!("store/sha256/ab/{sha}")),
            Some(Entry::Stored(sha.clone()))
        );
        for bad in [
            "../manualhive.db",
            "/manualhive.db",
            "./manifest.json",
            "store/sha256/ab/../../../../etc/passwd",
            &format!("store/sha256/cd/{sha}"),
            &format!("store/sha256/AB/{sha}"),
            &format!("store/sha256/ab/{sha}/x"),
            &format!("/store/sha256/ab/{sha}"),
            "store/sha256/ab/short",
            "index/meta.json",
            "library/Kitchen/x.pdf",
            "C:\\manualhive.db",
            "",
        ] {
            assert_eq!(classify(bad), None, "{bad:?}");
        }
    }

    /// A real backup of an empty library, plus a ZIP with an extra stored
    /// entry (`bytes` under its hash name), deflated.
    fn archives(dir: &Path, bytes: &[u8]) -> (PathBuf, PathBuf) {
        let src = dir.join("src");
        Database::open_in_dir(&src).unwrap();
        let good = dir.join("good.zip");
        create(&src, &good).unwrap();
        let mut a = ZipArchive::new(std::fs::File::open(&good).unwrap()).unwrap();
        let mut out = ZipWriter::new(std::fs::File::create(dir.join("extra.zip")).unwrap());
        for i in 0..a.len() {
            out.raw_copy_file(a.by_index_raw(i).unwrap()).unwrap();
        }
        let sha: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        out.start_file(
            format!("store/sha256/{}/{sha}", &sha[..2]),
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        out.write_all(bytes).unwrap();
        out.finish().unwrap();
        (good, dir.join("extra.zip"))
    }

    #[test]
    fn restore_refuses_zip_bombs_and_full_disks() {
        let tmp = tempfile::tempdir().unwrap();
        // 8 MiB of zeros deflate to ~8 KiB: far beyond the ratio limit.
        let (good, bomb) = archives(tmp.path(), &vec![0u8; 8 * 1024 * 1024]);
        let target = tmp.path().join("t1");
        let err = restore(&bomb, &target).unwrap_err().to_string();
        assert!(err.contains("compressed more than"), "{err}");
        assert!(!target.exists());

        // Too little free space for what the archive declares: refused
        // before anything is written.
        let target = tmp.path().join("t2");
        let err = restore_checked(&good, &target, |_| Some(1024))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not enough free space"), "{err}");
        assert!(!target.exists());
        // Enough space (and the real probe) restores.
        assert!(available_space(tmp.path()).is_some_and(|n| n > 0));
        restore_checked(&good, &tmp.path().join("t3"), |_| Some(u64::MAX)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn backup_is_private_and_restored_files_have_safe_modes() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let pdf = b"%PDF-1.4 a stored original".to_vec();
        let (good, extra) = archives(tmp.path(), &pdf);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&good), 0o600, "the backup holds credential hashes");
        // The extra entry is not referenced by the database: still restored
        // and hash-checked, as a store file.
        let target = tmp.path().join("restored");
        restore(&extra, &target).unwrap();
        assert_eq!(mode(&target.join(DB_FILE)), 0o600);
        let sha: String = Sha256::digest(&pdf)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let stored = path_for(&target.join(STORE_DIR), &sha).unwrap();
        assert_eq!(mode(&stored), STORE_FILE_MODE);
    }

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0), "19700101-000000");
        assert_eq!(timestamp(1_796_684_623), "20261207-230343");
    }
}
