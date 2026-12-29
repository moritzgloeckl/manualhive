//! The derived cache of Paperless-linked files (`<data>/cache/paperless`):
//! a linked document's file is fetched from Paperless-ngx when someone
//! opens it and kept here for the next views, up to [`CAP_BYTES`] in all.
//! The least recently used files go first ([`evict`]; a hit refreshes the
//! file's modification time). Files are named `<key>.<sha256 start>.<ext>`
//! with [`key`] = Paperless id + server. Nothing here is an original: the whole
//! directory can be deleted at any time.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use manualhive_core::store::FileKind;

/// Most bytes kept in the cache.
pub const CAP_BYTES: u64 = 512 * 1024 * 1024;

/// The cache directory below the data directory's cache.
pub fn dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("paperless")
}

fn ext(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Pdf => "pdf",
        FileKind::Jpeg => "jpg",
        FileKind::Png => "png",
        FileKind::Webp => "webp",
        FileKind::Tiff => "tif",
    }
}

fn kind_of(ext: &str) -> Option<FileKind> {
    Some(match ext {
        "pdf" => FileKind::Pdf,
        "jpg" => FileKind::Jpeg,
        "png" => FileKind::Png,
        "webp" => FileKind::Webp,
        "tif" => FileKind::Tiff,
        _ => return None,
    })
}

/// The cache key of a linked Paperless document: its Paperless id and the
/// server it lives on. Document ids of Manual Hive and Paperless ids are
/// both reused after deletions; the key names the file on that server, so
/// a new link never finds the file of an older one.
pub fn key(paperless_id: i64, origin: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(origin.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{paperless_id}-{hex}")
}

/// The fill lock of each cache key: one download per file at a time, while
/// other files are fetched in parallel. Entries are dropped once
/// nobody holds them.
#[derive(Debug, Clone, Default)]
pub struct FillLocks {
    locks: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
        >,
    >,
}

impl FillLocks {
    /// The lock of `key` (lock it with `.lock().await`).
    pub fn get(&self, key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, w| w.strong_count() > 0);
        if let Some(l) = map.get(key).and_then(std::sync::Weak::upgrade) {
            return l;
        }
        let l = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        map.insert(key.to_owned(), std::sync::Arc::downgrade(&l));
        l
    }

    /// Keys with a live lock (tests).
    pub fn len(&self) -> usize {
        let map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        map.values().filter(|w| w.strong_count() > 0).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A cached file.
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub kind: FileKind,
    pub size: u64,
    /// The start of the file's SHA-256 (part of its name): the ETag changes
    /// whenever the content does, even at the same size.
    pub tag: String,
}

/// Splits a cache file name `<key>.<tag>.<ext>` of `key`.
fn parse_name(name: &str, key: &str) -> Option<(String, FileKind)> {
    let rest = name.strip_prefix(key)?.strip_prefix('.')?;
    let (tag, ext) = rest.split_once('.')?;
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((tag.to_owned(), kind_of(ext)?))
}

/// The cached file of `key`, if any (its modification time is refreshed:
/// recently used).
pub async fn get(cache_dir: &Path, key: &str) -> Option<Entry> {
    let dir = dir(cache_dir);
    let key = key.to_owned();
    tokio::task::spawn_blocking(move || {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((tag, kind)) = parse_name(&name, &key) else {
                continue;
            };
            let path = entry.path();
            let meta = std::fs::metadata(&path).ok()?;
            if let Ok(f) = std::fs::File::options().write(true).open(&path) {
                let _ = f.set_modified(SystemTime::now());
            }
            return Some(Entry {
                path,
                kind,
                size: meta.len(),
                tag,
            });
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Moves a downloaded file into the cache under `key` (replacing an older
/// copy) and evicts older files beyond `cap` bytes.
pub async fn put(
    cache_dir: &Path,
    key: &str,
    received: crate::store::Received,
    kind: FileKind,
    cap: u64,
) -> std::io::Result<Entry> {
    let dir = dir(cache_dir);
    forget(cache_dir, key).await;
    let size = received.size;
    let tag: String = received.sha256.chars().take(16).collect();
    let path = dir.join(format!("{key}.{tag}.{}", ext(kind)));
    let dest = path.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        received.persist(&dest)?;
        evict(&dir, cap, Some(&dest))?;
        Ok(())
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(Entry {
        path,
        kind,
        size,
        tag,
    })
}

/// Removes the cached file of `key` (deleted or converted documents).
pub async fn forget(cache_dir: &Path, key: &str) {
    let dir = dir(cache_dir);
    let key = key.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                if parse_name(&e.file_name().to_string_lossy(), &key).is_some() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    })
    .await;
}

/// Deletes the least recently used files until the directory holds at most
/// `cap` bytes; `keep` (the file just added) goes last.
pub fn evict(dir: &Path, cap: u64, keep: Option<&Path>) -> std::io::Result<usize> {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((used, meta.len(), e.path()));
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    // Oldest first; the kept file sorts last.
    files.sort_by_key(|f| (keep.is_some_and(|k| k == f.2), f.0));
    let mut removed = 0;
    for (_, size, path) in files {
        if total <= cap {
            break;
        }
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn least_recently_used_go_first() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let t0 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        for (i, name) in ["1.pdf", "2.pdf", "3.pdf"].iter().enumerate() {
            let p = d.join(name);
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(i as u64 * 10))
                .unwrap();
        }
        // 1.pdf was used most recently.
        let f = std::fs::File::options()
            .write(true)
            .open(d.join("1.pdf"))
            .unwrap();
        f.set_modified(t0 + std::time::Duration::from_secs(100))
            .unwrap();
        assert_eq!(evict(d, 200, None).unwrap(), 1);
        assert!(!d.join("2.pdf").exists());
        assert!(d.join("1.pdf").exists() && d.join("3.pdf").exists());
        // The file just added stays even when it alone is over the cap.
        assert_eq!(evict(d, 50, Some(&d.join("3.pdf"))).unwrap(), 1);
        assert!(d.join("3.pdf").exists() && !d.join("1.pdf").exists());
    }

    #[test]
    fn keys_names_and_locks() {
        let a = key(12, "http://paperless.lan:8000");
        let b = key(12, "http://other.lan:8000");
        assert_ne!(a, b, "the same Paperless id on another server");
        assert!(a.starts_with("12-"));
        assert_eq!(
            parse_name(&format!("{a}.0123abcd.pdf"), &a).map(|(t, _)| t),
            Some("0123abcd".to_owned())
        );
        // Another key that starts the same does not match.
        assert!(parse_name(&format!("{a}.0123abcd.pdf"), "12").is_none());
        assert!(parse_name(&format!("{a}.zz.pdf"), &a).is_none());
        assert!(parse_name(&format!("{a}.01.exe"), &a).is_none());

        let locks = FillLocks::default();
        let l1 = locks.get("a");
        let l2 = locks.get("a");
        assert!(std::sync::Arc::ptr_eq(&l1, &l2));
        let other = locks.get("b");
        assert!(!std::sync::Arc::ptr_eq(&l1, &other));
        drop((l1, l2, other));
        assert!(locks.is_empty());
    }
}
