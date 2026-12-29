//! Manual Hive database layer: SQLite (bundled, WAL, foreign keys) with embedded,
//! versioned migrations and one repository module per aggregate.
//!
//! Repository functions take a `&Connection`; a `rusqlite::Transaction` derefs to
//! a connection, so callers compose several calls atomically by passing `&tx`.
//! The schema itself is documented in `migrations/*.sql`.
//!
//! Connections are cheap to open; [`Database`] is a cloneable handle that opens a
//! correctly configured connection per unit of work (WAL allows concurrent
//! readers alongside one writer).

pub mod ai;
pub mod ai_answers;
pub mod ai_figures;
pub mod ai_suggest;
pub mod ai_text;
pub mod anchor;
pub mod annotations;
pub mod api_tokens;
pub mod brands;
pub mod cheat_sheets;
pub mod code_cards;
pub mod consumables;
pub mod devices;
pub mod documents;
pub mod embeddings;
pub mod essentials;
pub mod favorites;
pub mod finder;
pub mod identities;
pub mod import_sources;
pub mod integrations;
pub mod jobs;
pub mod labels;
pub mod links;
pub mod locations;
pub mod maintenance;
pub mod migrate;
pub mod nameplates;
pub mod notes;
pub mod notify;
pub mod outbound;
pub mod pages;
pub mod passkeys;
pub mod pins;
pub mod recalls;
pub mod search_queue;
pub mod sessions;
pub mod settings;
pub mod share_links;
pub mod source_watch;
pub mod spaces;
pub mod synonyms;
pub mod users;
pub mod warranty;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};

pub use rusqlite;

/// Errors from the database layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(
        "database schema version {found} is newer than this build supports ({supported}); \
         upgrade Manual Hive"
    )]
    SchemaTooNew { found: i64, supported: i64 },
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("conflict: {0}")]
    Conflict(String),
}

pub type Result<T, E = DbError> = std::result::Result<T, E>;

/// SQL expression for "now" in the timestamp unit used everywhere (ms since epoch).
pub const NOW_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

/// Current time in ms since the Unix epoch (the unit of every timestamp column).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// How long a connection waits for a lock held by another connection.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Cloneable handle to the database file.
#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

impl Database {
    /// Opens (creating if needed) the database at `path` and applies pending
    /// migrations. Parent directories are created.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        make_private(&path)?;
        let mut conn = connect(&path)?;
        migrate::run(&mut conn)?;
        Ok(Database { path })
    }

    /// A handle to `<data_dir>/manualhive.db` that touches nothing on disk
    /// yet: no file is created and no migration runs until
    /// [`migrate`](Self::migrate) (or the first connection). The server uses
    /// it to take the data directory's index lock before any side effect.
    pub fn at_dir(data_dir: &Path) -> Self {
        Database {
            path: data_dir.join(manualhive_core::config::DB_FILE),
        }
    }

    /// Creates the file if needed and applies pending migrations.
    pub fn migrate(&self) -> Result<()> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        make_private(&self.path)?;
        let mut conn = connect(&self.path)?;
        migrate::run(&mut conn).map(drop)
    }

    /// Opens `<data_dir>/manualhive.db` (see [`manualhive_core::config::DB_FILE`]).
    pub fn open_in_dir(data_dir: &Path) -> Result<Self> {
        Self::open(data_dir.join(manualhive_core::config::DB_FILE))
    }

    /// A new configured connection (WAL, foreign keys, busy timeout).
    pub fn connect(&self) -> Result<Connection> {
        connect(&self.path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The database holds password hashes, session hashes and the write-only
/// integration secrets: it is created readable and writable by its owner
/// only (SQLite gives its `-wal` and `-shm` files the same mode), and a file
/// left readable by others (an older version, a umask of 022) is tightened.
/// A file whose mode cannot be changed (EPERM: owned by another user) only
/// gets a warning, so the server still starts.
fn make_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let mut names = vec![path.to_owned()];
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            names.push(PathBuf::from(p));
        }
        for p in names {
            // Never follow a symlink planted next to the database.
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            let mode = meta.permissions().mode();
            if meta.is_file() && mode & 0o077 != 0 {
                match std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode & 0o700)) {
                    Ok(()) => {}
                    // Not ours to change (a file another user owns, e.g. a
                    // group-writable 0664 database shared on purpose, or
                    // an immutable one): start anyway, with a warning.
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        tracing::warn!(
                            path = %p.display(),
                            mode = format_args!("{:o}", mode & 0o777),
                            "the database file is readable by other users and its mode \
                             cannot be changed ({e}); make it 0600 by hand"
                        );
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Opens a connection to `path` and applies the per-connection settings.
/// Does not migrate; use [`Database::open`] for that.
pub fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    configure(&conn)?;
    Ok(conn)
}

/// A migrated in-memory database (tests, tools). No WAL in memory.
pub fn open_in_memory() -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate::run(&mut conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    enable_wal(conn)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

/// Switches the database to WAL mode (persistent in the file; a no-op once set).
///
/// Changing the journal mode needs an exclusive lock, and SQLite reports
/// `SQLITE_BUSY` for it *without* calling the busy handler when another
/// connection holds a lock it cannot wait for (e.g. several processes or
/// threads opening a fresh database at once, one of them converting it to WAL
/// or migrating). `busy_timeout` therefore does not cover this pragma, so it is
/// retried here with a short backoff for up to [`BUSY_TIMEOUT`].
fn enable_wal(conn: &Connection) -> Result<()> {
    let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
    let mut delay = Duration::from_millis(1);
    loop {
        // Returns the resulting mode as a row ("memory" for in-memory DBs).
        match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
            Ok(_) => return Ok(()),
            Err(e) if is_busy(&e) && std::time::Instant::now() < deadline => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// True for `SQLITE_BUSY` (any extended code).
fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy
    )
}

/// Reads a string enum column (see `manualhive_core::domain`).
pub(crate) struct Enum<T>(pub T);

impl<T> FromSql for Enum<T>
where
    T: std::str::FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        s.parse()
            .map(Enum)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// Reads a JSON text column into a typed value.
pub(crate) struct Json<T>(pub T);

impl<T: serde::de::DeserializeOwned> FromSql for Json<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        serde_json::from_str(s)
            .map(Json)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// Maps "no rows" to [`DbError::NotFound`].
pub(crate) fn found<T>(r: rusqlite::Result<T>, what: &'static str) -> Result<T> {
    match r {
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(DbError::NotFound(what)),
        other => Ok(other?),
    }
}

/// Maps "no rows" to `None`.
pub(crate) fn optional<T>(r: rusqlite::Result<T>) -> Result<Option<T>> {
    match r {
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        other => Ok(Some(other?)),
    }
}

/// Fails with [`DbError::NotFound`] when an UPDATE/DELETE touched no row.
pub(crate) fn affected(n: usize, what: &'static str) -> Result<()> {
    if n == 0 {
        Err(DbError::NotFound(what))
    } else {
        Ok(())
    }
}

/// Trims and rejects empty strings for required names.
pub(crate) fn required(value: &str, field: &str) -> Result<String> {
    let v = value.trim();
    if v.is_empty() {
        Err(DbError::Invalid(format!("{field} must not be empty")))
    } else {
        Ok(v.to_owned())
    }
}

/// Trims optional strings; empty becomes `None`.
pub(crate) fn opt_trim(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

#[cfg(all(test, unix))]
mod private_file_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::make_private;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn readable_database_is_tightened() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("manualhive.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o664)).unwrap();
        make_private(&db).unwrap();
        assert_eq!(mode(&db), 0o600);
    }

    /// A database file whose mode cannot be changed (EPERM, e.g.
    /// a group-owned 0664 file of another user) is left as it is with a
    /// warning instead of stopping the server. EPERM is produced for real
    /// with an immutable file (`chattr +i`, root only), else skipped.
    #[test]
    fn unchangeable_mode_only_warns() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("manualhive.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o664)).unwrap();
        let immutable = Command::new("chattr")
            .arg("+i")
            .arg(&db)
            .status()
            .is_ok_and(|s| s.success());
        if !immutable {
            eprintln!("SKIPPED unchangeable_mode_only_warns: chattr +i needs root and ext4/xfs");
            return;
        }
        let result = make_private(&db);
        let _ = Command::new("chattr").arg("-i").arg(&db).status();
        result.expect("EPERM is only a warning");
        assert_eq!(mode(&db), 0o664, "left as it was");
    }
}
