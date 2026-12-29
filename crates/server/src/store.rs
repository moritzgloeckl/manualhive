//! Writing to and reading from the content-addressed store
//! (`<data>/store/sha256/ab/<sha256>`, see [`manualhive_core::store`]).
//!
//! Uploads stream into a temporary file in `<data>/tmp` while being hashed —
//! a file is never held in memory — and are then moved into the store with an
//! atomic rename. A file already in the store (same hash) is left untouched:
//! originals are never modified.

use std::io;
use std::path::{Path, PathBuf};

use manualhive_core::store::{FileKind, SNIFF_LEN, path_for, sniff};
use sha2::{Digest, Sha256};
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

/// Prefix of temporary upload files (see [`clean_tmp`]).
const TMP_PREFIX: &str = "upload-";

/// A file being received.
pub struct Upload {
    file: tokio::fs::File,
    /// Deletes the temporary file when dropped (unless persisted).
    temp: TempPath,
    hasher: Sha256,
    size: u64,
    head: Vec<u8>,
}

/// A completely received file, still in the temporary directory.
pub struct Received {
    temp: TempPath,
    pub sha256: String,
    pub size: u64,
    /// Type by magic bytes; `None` for unsupported files.
    pub kind: Option<FileKind>,
}

impl Upload {
    /// Starts a new temporary file in `tmp_dir` (created if needed).
    pub async fn new(tmp_dir: &Path) -> io::Result<Self> {
        let dir = tmp_dir.to_owned();
        let named = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            tempfile::Builder::new()
                .prefix(TMP_PREFIX)
                .suffix(".part")
                .tempfile_in(&dir)
        })
        .await
        .map_err(io::Error::other)??;
        let (file, temp) = named.into_parts();
        Ok(Upload {
            file: tokio::fs::File::from_std(file),
            temp,
            hasher: Sha256::new(),
            size: 0,
            head: Vec::with_capacity(SNIFF_LEN),
        })
    }

    /// Appends a chunk (hashing it on the way).
    pub async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        if self.head.len() < SNIFF_LEN {
            let n = (SNIFF_LEN - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..n]);
        }
        self.hasher.update(chunk);
        self.file.write_all(chunk).await?;
        self.size += chunk.len() as u64;
        Ok(())
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The file type once enough bytes have arrived to decide, `None` before.
    pub fn early_kind(&self) -> Option<Option<FileKind>> {
        (self.head.len() >= SNIFF_LEN).then(|| sniff(&self.head))
    }

    /// Flushes the file to disk and returns its hash.
    pub async fn finish(mut self) -> io::Result<Received> {
        self.file.flush().await?;
        self.file.sync_all().await?;
        drop(self.file);
        Ok(Received {
            temp: self.temp,
            sha256: hex(&self.hasher.finalize()),
            size: self.size,
            kind: sniff(&self.head),
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

impl Received {
    /// Moves the file to `dest` (outside the store: a cache), replacing what
    /// is there.
    pub fn persist(self, dest: &Path) -> io::Result<()> {
        self.temp.persist(dest).map(|_| ()).map_err(|e| e.error)
    }
}

/// Moves a received file into the store. When the store already has the
/// content, the existing file is kept and the temporary one deleted. Returns
/// the stored path and whether the file was newly placed by this call.
pub async fn commit(store_dir: &Path, received: Received) -> io::Result<(PathBuf, bool)> {
    let dest =
        path_for(store_dir, &received.sha256).ok_or_else(|| io::Error::other("invalid hash"))?;
    tokio::task::spawn_blocking(move || {
        let parent = dest.parent().expect("store path has a parent");
        std::fs::create_dir_all(parent)?;
        if dest.is_file() {
            drop(received.temp); // deletes the temporary copy
            return Ok((dest, false));
        }
        received.temp.persist(&dest).map_err(|e| e.error)?;
        set_mode(&dest, STORE_FILE_MODE)?;
        // Make the rename durable.
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok((dest, true))
    })
    .await
    .map_err(io::Error::other)?
}

/// Mode of stored originals: read-only for everyone. The mirror
/// (`data/library`) and the export (`data/export/files`) hard-link these
/// files, so an editor saving "in place" there fails instead of silently
/// changing the original (whose name is its hash).
pub const STORE_FILE_MODE: u32 = 0o444;

/// Sets the Unix permission bits of `path` (no-op elsewhere).
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// How [`prepare_data_dir`] found the data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataDir {
    /// Created now, readable by the server's user only (0700).
    Created,
    /// It was there and others cannot read it.
    Private,
    /// It was there and other users can read or enter it (mode given); left
    /// as it is (Unraid shares, SMB exports and NAS tools set their own
    /// modes), only reported.
    OpenToOthers(u32),
}

/// Makes sure the data folder exists. A folder the server creates
/// is 0700 (missing parent folders too), so the database, the stored
/// manuals and backups below it are private whatever the umask; folders
/// made inside it later (`index/`, `store/`, `tmp/`, …) keep the umask's
/// mode but cannot be reached by others through it. An existing folder is
/// never changed: one that others can read or enter is reported, and the
/// caller warns.
pub fn prepare_data_dir(dir: &Path) -> io::Result<DataDir> {
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o007 != 0 {
                    return Ok(DataDir::OpenToOthers(mode));
                }
            }
            Ok(DataDir::Private)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a folder", dir.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
            // The umask can only take bits away; make it exactly 0700.
            set_mode(dir, 0o700)?;
            Ok(DataDir::Created)
        }
        Err(e) => Err(e),
    }
}

/// [`prepare_data_dir`] with its outcome logged: a data folder open to other
/// users gets a startup warning.
pub fn prepare_data_dir_logged(dir: &Path) -> io::Result<()> {
    match prepare_data_dir(dir)? {
        DataDir::Created => {
            tracing::info!(path = %dir.display(), "data folder created (mode 0700)");
        }
        DataDir::Private => {}
        DataDir::OpenToOthers(mode) => tracing::warn!(
            path = %dir.display(),
            mode = format_args!("{mode:o}"),
            "the data folder can be read by other users of this machine; it holds the \
             database and your manuals. Consider `chmod 700` on it (left unchanged)"
        ),
    }
    Ok(())
}

/// Makes every file in the store [`STORE_FILE_MODE`] (stores written by
/// older versions had writable files). Returns how many were changed.
pub fn make_read_only(store_dir: &Path) -> io::Result<usize> {
    fn walk(dir: &Path, changed: &mut usize) -> io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                walk(&entry.path(), changed)?;
            } else if ty.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = entry.metadata()?.permissions().mode() & 0o7777;
                    if mode != STORE_FILE_MODE {
                        set_mode(&entry.path(), STORE_FILE_MODE)?;
                        *changed += 1;
                    }
                }
            }
        }
        Ok(())
    }
    let mut changed = 0;
    walk(store_dir, &mut changed)?;
    Ok(changed)
}

/// Deletes a stored file; a missing file is not an error.
pub async fn remove(store_dir: &Path, sha256: &str) -> io::Result<()> {
    let Some(path) = path_for(store_dir, sha256) else {
        return Ok(());
    };
    match tokio::fs::remove_file(&path).await {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes temporary upload files left behind by a crash (call at startup,
/// before serving).
pub fn clean_tmp(tmp_dir: &Path) -> io::Result<usize> {
    let entries = match std::fs::read_dir(tmp_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut n = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(TMP_PREFIX) && entry.path().is_file() {
            std::fs::remove_file(entry.path())?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn data_dir_is_created_private_and_existing_ones_are_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let root = tempfile::tempdir().unwrap();
        // Created (with a missing parent): 0700, whatever the umask.
        let data = root.path().join("srv/manualhive");
        assert_eq!(prepare_data_dir(&data).unwrap(), DataDir::Created);
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(data.parent().unwrap()), 0o700);
        assert_eq!(prepare_data_dir(&data).unwrap(), DataDir::Private);
        // An existing folder open to others is reported, never changed.
        let shared = root.path().join("appdata");
        std::fs::create_dir(&shared).unwrap();
        set_mode(&shared, 0o775).unwrap();
        assert_eq!(
            prepare_data_dir(&shared).unwrap(),
            DataDir::OpenToOthers(0o775)
        );
        assert_eq!(mode(&shared), 0o775);
        prepare_data_dir_logged(&shared).unwrap();
        assert_eq!(mode(&shared), 0o775);
        // Group access alone (Unraid's users group) is not reported.
        set_mode(&shared, 0o770).unwrap();
        assert_eq!(prepare_data_dir(&shared).unwrap(), DataDir::Private);
        // A file in its place is an error.
        let file = root.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(prepare_data_dir(&file).is_err());
    }

    use super::*;

    #[tokio::test]
    async fn stream_hash_commit_dedupe_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let (tmp, store) = (dir.path().join("tmp"), dir.path().join("store"));
        let body = b"%PDF-1.4\nhello";
        let receive = |chunks: Vec<&'static [u8]>| {
            let tmp = tmp.clone();
            async move {
                let mut up = Upload::new(&tmp).await.unwrap();
                for c in chunks {
                    up.write(c).await.unwrap();
                }
                up.finish().await.unwrap()
            }
        };
        let r = receive(vec![&body[..4], &body[4..]]).await;
        assert_eq!(r.size, body.len() as u64);
        assert_eq!(r.kind, Some(FileKind::Pdf));
        assert_eq!(r.sha256, hex(&Sha256::digest(body)));
        let (path, placed) = commit(&store, r).await.unwrap();
        assert!(placed);
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert!(path.starts_with(store.join("sha256").join(&hex(&Sha256::digest(body))[..2])));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o444, "stored originals are read-only");
            // Older stores are fixed up at startup.
            set_mode(&path, 0o600).unwrap();
            std::fs::write(store.join("sha256").join("stray"), b"x").unwrap();
            assert_eq!(make_read_only(&store).unwrap(), 2);
            assert_eq!(mode(&path), 0o444);
            assert_eq!(make_read_only(&store).unwrap(), 0);
            std::fs::remove_file(store.join("sha256").join("stray")).unwrap();
        }

        // Same content again: the stored file is kept, the temp file removed.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        let r = receive(vec![body]).await;
        assert_eq!(commit(&store, r).await.unwrap(), (path.clone(), false));
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);

        // A dropped (aborted) upload leaves nothing behind.
        let mut up = Upload::new(&tmp).await.unwrap();
        up.write(b"partial").await.unwrap();
        drop(up);
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);

        std::fs::write(tmp.join("upload-stale.part"), b"x").unwrap();
        std::fs::write(tmp.join("keep.txt"), b"x").unwrap();
        assert_eq!(clean_tmp(&tmp).unwrap(), 1);
        assert!(tmp.join("keep.txt").exists());

        remove(&store, &hex(&Sha256::digest(body))).await.unwrap();
        assert!(!path.exists());
        remove(&store, &hex(&Sha256::digest(body))).await.unwrap();
    }
}
