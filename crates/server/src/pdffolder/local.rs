//! A folder on this machine as a sync target. Everything below the folder
//! is reached one step at a time without following links
//! ([`crate::sources::safe_fs`]): whoever else can write there cannot make
//! the server write or remove files elsewhere.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, fchmod, fstat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};

use super::Entry;
use super::sync::{Error, LIST, MAX_LIST_BYTES, Target};
use crate::sources::safe_fs;

/// Files being written; renamed into place when complete.
const TMP: &str = ".manualhive-tmp";

#[derive(Debug, Clone)]
pub(super) struct Local {
    root: Arc<OwnedFd>,
    /// Permissions of new files, from the folder's own (without `x`): a
    /// share others can read stays readable whatever the server's umask.
    file_mode: Mode,
    dir_mode: Mode,
}

/// Errors that are about one file, not about the folder.
fn error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::InvalidFilename
        | io::ErrorKind::IsADirectory
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::NotFound
        | io::ErrorKind::PermissionDenied
        | io::ErrorKind::Other => Error::File(e.to_string()),
        _ => Error::Stop(e.to_string()),
    }
}

fn split(path: &str) -> (&Path, &str) {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    (Path::new(dir), name)
}

impl Local {
    pub(super) fn open(root: &Path) -> Result<Local, Error> {
        let fd = safe_fs::open_root(root)
            .map_err(|e| Error::Stop(format!("cannot open the folder {}: {e}", root.display())))?;
        let mode = fstat(&fd).map_err(|e| Error::Stop(e.to_string()))?.st_mode;
        Ok(Local {
            root: Arc::new(fd),
            file_mode: Mode::from_raw_mode((mode & 0o666) | 0o600),
            dir_mode: Mode::from_raw_mode((mode & 0o2777) | 0o700),
        })
    }

    async fn blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Local) -> io::Result<R> + Send + 'static,
    ) -> Result<R, Error> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || f(&this))
            .await
            .map_err(|e| Error::Stop(e.to_string()))?
            .map_err(error)
    }

    /// The folder `dir`, made with the right permissions where missing.
    fn make_dir(&self, dir: &Path) -> io::Result<OwnedFd> {
        let mut cur = self.root.try_clone()?;
        for part in dir.components() {
            let part: &Path = part.as_ref();
            cur = match safe_fs::open_dir(&cur, part, false) {
                Ok(fd) => fd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let fd = safe_fs::open_dir(&cur, part, true)?;
                    // Some network shares have no permissions to set.
                    let _ = fchmod(&fd, self.dir_mode);
                    fd
                }
                Err(e) => return Err(e),
            };
        }
        Ok(cur)
    }

    /// Writes `src` as `name` in `dir`: complete or not at all.
    fn write(&self, dir: &OwnedFd, name: &str, src: &mut dyn Read) -> io::Result<()> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match unlinkat(dir, TMP, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        let mut file = File::from(openat(dir, TMP, flags, self.file_mode)?);
        let _ = fchmod(file.as_fd(), self.file_mode);
        let done = io::copy(src, &mut file)
            .and_then(|_| file.flush())
            .and_then(|()| file.sync_all())
            .and_then(|()| Ok(renameat(dir, TMP, dir, name)?));
        if done.is_err() {
            let _ = unlinkat(dir, TMP, AtFlags::empty());
        }
        done
    }
}

/// `Ok(None)` for something that is not there.
fn found<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Target for Local {
    async fn list(&self) -> Result<Option<Vec<u8>>, Error> {
        self.blocking(|l| {
            let Some(file) = found(safe_fs::open_file(&l.root, Path::new(LIST)))? else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            file.take(MAX_LIST_BYTES).read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        })
        .await
        .map_err(|e| Error::Stop(format!("cannot read {LIST}: {e}")))
    }

    async fn save_list(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.blocking(move |l| l.write(&l.root, LIST, &mut bytes.as_slice()))
            .await
            .map_err(|e| Error::Stop(format!("cannot write to the folder: {e}")))
    }

    async fn sizes(&self, paths: &[&str]) -> Result<HashMap<String, u64>, Error> {
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
        self.blocking(move |l| {
            let mut out = HashMap::new();
            for path in paths {
                let (dir, name) = split(&path);
                let st = match safe_fs::open_dir(&l.root, dir, false) {
                    Ok(dir) => match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(st) => st,
                        Err(Errno::NOENT) => continue,
                        Err(e) => return Err(e.into()),
                    },
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    // A link or file where a folder should be.
                    Err(_) => {
                        out.insert(path, u64::MAX);
                        continue;
                    }
                };
                let file = FileType::from_raw_mode(st.st_mode) == FileType::RegularFile;
                let size = u64::try_from(st.st_size).unwrap_or(0);
                out.insert(path, if file { size } else { u64::MAX });
            }
            Ok(out)
        })
        .await
    }

    async fn sha256(&self, path: &str) -> Result<String, Error> {
        let path = PathBuf::from(path);
        self.blocking(move |l| {
            let mut file = safe_fs::open_file(&l.root, &path)?;
            let mut h = Sha256::new();
            let mut buf = vec![0; 64 * 1024];
            loop {
                match file.read(&mut buf)? {
                    0 => break,
                    n => h.update(&buf[..n]),
                }
            }
            Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
        })
        .await
    }

    async fn put(&self, path: &str, entry: &Entry) -> Result<(), Error> {
        let (path, src) = (path.to_owned(), entry.path.clone());
        self.blocking(move |l| {
            let (dir, name) = split(&path);
            let mut src = File::open(src)?;
            l.write(&l.make_dir(dir)?, name, &mut src)
        })
        .await
    }

    async fn remove(&self, path: &str, size: u64) -> Result<(), Error> {
        let path = path.to_owned();
        self.blocking(move |l| {
            let (dir, name) = split(&path);
            let Some(dir) = found(safe_fs::open_dir(&l.root, dir, false))? else {
                return Ok(());
            };
            match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                // Changed since (or no file at all): somebody's work, kept.
                Ok(st)
                    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
                        || u64::try_from(st.st_size).ok() != Some(size) =>
                {
                    Ok(())
                }
                Ok(_) => Ok(unlinkat(&dir, name, AtFlags::empty())?),
                Err(Errno::NOENT) => Ok(()),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    async fn remove_empty_dir(&self, dir: &str) -> Result<(), Error> {
        let dir = dir.to_owned();
        self.blocking(move |l| {
            let (parent, name) = split(&dir);
            let Some(parent) = found(safe_fs::open_dir(&l.root, parent, false))? else {
                return Ok(());
            };
            // `rmdir` refuses a folder with anything in it.
            match unlinkat(&parent, name, AtFlags::REMOVEDIR) {
                Ok(()) | Err(Errno::NOENT | Errno::NOTEMPTY | Errno::EXIST) => Ok(()),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }
}
