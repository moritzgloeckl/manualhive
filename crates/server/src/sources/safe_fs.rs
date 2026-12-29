//! Opening and moving files in the watch folder without ever following a
//! symbolic link.
//!
//! Anyone who can write to the watch folder could otherwise plant links
//! (`failed` → `/somewhere`) and make the server read or write files
//! outside it. Every path below the watch folder is walked one component
//! at a time from a handle on the folder itself, each step opened with
//! `O_NOFOLLOW`; a link (or anything that is not a folder) on the way is
//! refused. Files are moved with `RENAME_NOREPLACE`, so an existing file
//! is never replaced, and notes are created with `O_EXCL | O_NOFOLLOW`.
//! The watch folder itself is the admin's choice and may be a link.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, CWD, Mode, OFlags, RenameFlags, linkat, mkdirat, openat, unlinkat};
use rustix::fs::{Dir, FileType, Stat, renameat_with, statat};
use rustix::io::Errno;
use rustix::path::Arg;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Most `name (n).ext` tried before a move gives up.
const MAX_NAMES: u32 = 9999;

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// The plain components of `rel`; anything else (`..`, `/`) is refused.
fn parts(rel: &Path) -> io::Result<Vec<&OsStr>> {
    rel.components()
        .map(|c| match c {
            Component::Normal(s) => Ok(s),
            _ => Err(io::Error::other(format!(
                "{} is not a plain relative path",
                rel.display()
            ))),
        })
        .collect()
}

/// `(parent, file name)` of a relative file path.
fn split(rel: &Path) -> io::Result<(&Path, &OsStr)> {
    let name = rel
        .file_name()
        .ok_or_else(|| io::Error::other(format!("{} has no file name", rel.display())))?;
    Ok((rel.parent().unwrap_or(Path::new("")), name))
}

fn refused(path: &Path, e: Errno) -> io::Error {
    if e == Errno::LOOP || e == Errno::NOTDIR {
        io::Error::other(format!(
            "{} is a symbolic link or not a folder (links are never followed)",
            path.display()
        ))
    } else {
        e.into()
    }
}

/// Opens the watch folder.
pub fn open_root(root: &Path) -> io::Result<OwnedFd> {
    Ok(openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Opens the folder `rel` below `dir`, one component at a time, refusing
/// links; with `create`, missing folders are made.
pub fn open_dir(dir: &OwnedFd, rel: &Path, create: bool) -> io::Result<OwnedFd> {
    let mut cur = dir.try_clone()?;
    let mut walked = PathBuf::new();
    for part in parts(rel)? {
        walked.push(part);
        if create {
            match mkdirat(&cur, part, Mode::from_raw_mode(0o755)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        cur = openat(&cur, part, dir_flags(), Mode::empty()).map_err(|e| refused(&walked, e))?;
    }
    Ok(cur)
}

/// Opens the file `rel` below `root` for reading, refusing links anywhere
/// on the way (the file itself included).
pub fn open_file(root: &OwnedFd, rel: &Path) -> io::Result<File> {
    let (parent, name) = split(rel)?;
    let dir = open_dir(root, parent, false)?;
    let fd = openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
        Mode::empty(),
    )
    .map_err(|e| refused(rel, e))?;
    Ok(File::from(fd))
}

/// `name`, then `stem (2).ext`, `stem (3).ext`, …
fn candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    std::iter::once(name.to_owned())
        .chain((2..=MAX_NAMES).map(move |n| format!("{stem} ({n}){ext}")))
}

/// Renames without ever replacing an existing name. File systems without
/// `RENAME_NOREPLACE` get a hard link (which fails when the name is taken)
/// plus an unlink.
fn rename_noreplace<P: Arg + Copy, Q: Arg + Copy>(
    src: &OwnedFd,
    from: P,
    dest: &OwnedFd,
    to: Q,
) -> Result<(), Errno> {
    match renameat_with(src, from, dest, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            linkat(src, from, dest, to, AtFlags::empty())?;
            unlinkat(src, from, AtFlags::empty())
        }
        r => r,
    }
}

/// (device, inode) of a stat.
#[allow(clippy::unnecessary_cast)] // the field types differ between targets
pub fn ident(st: &Stat) -> (u64, u64) {
    (st.st_dev as u64, st.st_ino as u64)
}

/// Modification time of a stat (as `std::fs::Metadata::modified` gives it).
#[allow(clippy::unnecessary_cast)] // the field types differ between targets
pub fn mtime(st: &Stat) -> Option<SystemTime> {
    let (sec, nsec) = (st.st_mtime as i64, st.st_mtime_nsec as u64);
    let whole = if sec >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(sec as u64))?
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(sec.unsigned_abs()))?
    };
    whole.checked_add(Duration::from_nanos(nsec))
}

/// The entries of the folder `dir` with their own stat (links are not
/// followed; `.`, `..` and names that are not UTF-8 are left out).
pub fn list(dir: &OwnedFd) -> io::Result<Vec<(String, Stat)>> {
    let mut out = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        // Gone since the listing: skipped.
        if let Ok(st) = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            out.push((name.to_owned(), st));
        }
    }
    Ok(out)
}

/// Prefix and suffix of a note's temporary name.
const NOTE_PREFIX: &str = ".manualhive-note-";
const NOTE_SUFFIX: &str = ".tmp";
/// Deepest subfolder [`sweep_temp_notes`] looks into.
const SWEEP_DEPTH: usize = 16;

/// Removes temporary notes (`.manualhive-note-*.tmp`) that a crash between
/// writing a note and renaming it left in `bucket` (`processed`/`failed`)
/// or its subfolders. Links are never followed; a missing
/// bucket is fine. Call it only while no move is running. Returns how many
/// notes were removed.
pub fn sweep_temp_notes(root: &OwnedFd, bucket: &str) -> io::Result<usize> {
    fn walk(dir: &OwnedFd, depth: usize, removed: &mut usize) -> io::Result<()> {
        for (name, st) in list(dir)? {
            match FileType::from_raw_mode(st.st_mode) {
                FileType::Directory if depth < SWEEP_DEPTH => {
                    // Gone or replaced by a link meanwhile: skipped.
                    if let Ok(sub) = open_dir(dir, Path::new(&name), false) {
                        walk(&sub, depth + 1, removed)?;
                    }
                }
                FileType::RegularFile
                    if name.starts_with(NOTE_PREFIX) && name.ends_with(NOTE_SUFFIX) =>
                {
                    match unlinkat(dir, name.as_str(), AtFlags::empty()) {
                        Ok(()) => *removed += 1,
                        Err(Errno::NOENT) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    let dir = match open_dir(root, Path::new(bucket), false) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    walk(&dir, 0, &mut removed)?;
    Ok(removed)
}

/// A note written in full under a temporary hidden name in `dir`.
struct TempNote<'a> {
    dir: &'a OwnedFd,
    name: String,
}

impl<'a> TempNote<'a> {
    fn write(dir: &'a OwnedFd, text: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let name = format!(
                "{NOTE_PREFIX}{}-{}{NOTE_SUFFIX}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let fd = match openat(
                dir,
                name.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o644),
            ) {
                Ok(fd) => fd,
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            };
            let note = TempNote { dir, name };
            // On a write error the half-written note is removed (Drop).
            let mut file = File::from(fd);
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            return Ok(note);
        }
    }
}

impl Drop for TempNote<'_> {
    fn drop(&mut self) {
        let _ = unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
    }
}

/// Moves the file `rel` to `bucket/rel` below `root` (keeping its
/// subfolders; `name (2).ext` when the name is taken), but only while it
/// is still the file `expect` (device, inode) names. With `note`, a
/// `<new name>.reason.txt` holding it is put next to the file; the note is
/// written in full before anything is moved. Returns where the file went,
/// relative to `root`, or `None` when the file is gone or was replaced
/// (it is left alone).
pub fn move_into(
    root: &OwnedFd,
    rel: &Path,
    bucket: &str,
    note: Option<&str>,
    expect: (u64, u64),
) -> io::Result<Option<PathBuf>> {
    let (parent, name) = split(rel)?;
    let name_str = name
        .to_str()
        .ok_or_else(|| io::Error::other("the file name is not valid UTF-8"))?;
    // The folder vanished since the scan: like a vanished file.
    let src = match open_dir(root, parent, false) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let still_there = |src: &OwnedFd| match statat(src, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => Ok(
            FileType::from_raw_mode(st.st_mode) == FileType::RegularFile && ident(&st) == expect
        ),
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(io::Error::from(e)),
    };
    if !still_there(&src)? {
        return Ok(None);
    }
    let dest_dir = Path::new(bucket).join(parent);
    let dest = open_dir(root, &dest_dir, true)?;
    let temp = note.map(|text| TempNote::write(&dest, text)).transpose()?;
    for candidate in candidates(name_str) {
        // The note takes its name first, so a file never ends up next to
        // somebody else's note.
        let note_name = format!("{candidate}.reason.txt");
        if let Some(t) = &temp {
            match rename_noreplace(&dest, t.name.as_str(), &dest, note_name.as_str()) {
                Ok(()) => {}
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        // Give the note back its temporary name (removed on drop).
        let undo_note = |t: &TempNote| {
            let _ = rename_noreplace(&dest, note_name.as_str(), &dest, t.name.as_str());
        };
        match rename_noreplace(&src, name, &dest, candidate.as_str()) {
            Ok(()) => {
                if let Some(t) = temp {
                    // Placed: nothing left to remove.
                    std::mem::forget(t);
                }
                return Ok(Some(dest_dir.join(candidate)));
            }
            Err(Errno::EXIST) => {
                if let Some(t) = &temp {
                    undo_note(t);
                }
            }
            Err(Errno::NOENT) => {
                if let Some(t) = &temp {
                    undo_note(t);
                }
                return Ok(None);
            }
            Err(e) => {
                if let Some(t) = &temp {
                    undo_note(t);
                }
                return Err(e.into());
            }
        }
    }
    Err(io::Error::other(format!(
        "{bucket}/ already holds {MAX_NAMES} files named like {name_str}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};

    fn id_of(p: &Path) -> (u64, u64) {
        let m = std::fs::symlink_metadata(p).unwrap();
        (m.dev(), m.ino())
    }

    /// Moves `rel` as it is now.
    fn mv(
        root: &OwnedFd,
        root_path: &Path,
        rel: &str,
        bucket: &str,
        note: Option<&str>,
    ) -> io::Result<Option<PathBuf>> {
        let id = id_of(&root_path.join(rel));
        move_into(root, Path::new(rel), bucket, note, id)
    }

    /// Hidden temporary notes left in `dir`.
    fn temp_notes(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with(".manualhive-note-")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn moves_never_follow_links_or_replace_files() {
        let dir = tempfile::tempdir().unwrap();
        let root_path = dir.path().join("w");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root_path.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let root = open_root(&root_path).unwrap();

        // A plain move, then a name collision.
        std::fs::write(root_path.join("a.pdf"), b"1").unwrap();
        assert_eq!(
            mv(&root, &root_path, "a.pdf", "processed", None).unwrap(),
            Some(PathBuf::from("processed/a.pdf"))
        );
        std::fs::write(root_path.join("a.pdf"), b"2").unwrap();
        assert_eq!(
            mv(&root, &root_path, "a.pdf", "processed", None).unwrap(),
            Some(PathBuf::from("processed/a (2).pdf"))
        );
        assert_eq!(
            std::fs::read(root_path.join("processed/a.pdf")).unwrap(),
            b"1"
        );

        // A stale note blocks its name too.
        std::fs::create_dir_all(root_path.join("failed")).unwrap();
        std::fs::write(root_path.join("failed/b.txt.reason.txt"), b"old").unwrap();
        std::fs::write(root_path.join("b.txt"), b"x").unwrap();
        assert_eq!(
            mv(&root, &root_path, "b.txt", "failed", Some("why")).unwrap(),
            Some(PathBuf::from("failed/b (2).txt"))
        );
        assert_eq!(
            std::fs::read_to_string(root_path.join("failed/b (2).txt.reason.txt")).unwrap(),
            "why"
        );
        assert_eq!(
            std::fs::read_to_string(root_path.join("failed/b.txt.reason.txt")).unwrap(),
            "old"
        );

        // A link inside the bucket is refused, nothing lands outside.
        symlink(&outside, root_path.join("failed/sub")).unwrap();
        std::fs::write(root_path.join("sub/c.txt"), b"x").unwrap();
        let err = mv(&root, &root_path, "sub/c.txt", "failed", Some("why")).unwrap_err();
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert!(root_path.join("sub/c.txt").exists());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(temp_notes(&root_path.join("failed")), 0);

        // Reading through a linked folder or a linked file is refused.
        symlink(&outside, root_path.join("linked")).unwrap();
        std::fs::write(outside.join("secret.pdf"), b"s").unwrap();
        assert!(open_file(&root, Path::new("linked/secret.pdf")).is_err());
        symlink(outside.join("secret.pdf"), root_path.join("l.pdf")).unwrap();
        assert!(open_file(&root, Path::new("l.pdf")).is_err());
        assert!(open_file(&root, Path::new("../outside/secret.pdf")).is_err());
    }

    #[test]
    fn a_vanished_folder_is_like_a_vanished_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("Dishwasher")).unwrap();
        std::fs::write(p.join("Dishwasher/a.pdf"), b"x").unwrap();
        let id = id_of(&p.join("Dishwasher/a.pdf"));
        std::fs::remove_dir_all(p.join("Dishwasher")).unwrap();
        let root = open_root(p).unwrap();
        assert_eq!(
            move_into(&root, Path::new("Dishwasher/a.pdf"), "processed", None, id).unwrap(),
            None
        );
        assert!(!p.join("processed").exists());
    }

    #[test]
    fn stale_temporary_notes_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let outside = p.join("outside");
        std::fs::create_dir_all(p.join("w/failed/sub")).unwrap();
        std::fs::create_dir_all(p.join("w/processed")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(p.join("w/failed/.manualhive-note-1-0.tmp"), b"half").unwrap();
        std::fs::write(p.join("w/failed/sub/.manualhive-note-1-1.tmp"), b"").unwrap();
        std::fs::write(p.join("w/failed/a.pdf.reason.txt"), b"keep").unwrap();
        std::fs::write(p.join("w/processed/.manualhive-note-2-0.tmp"), b"").unwrap();
        std::fs::write(outside.join(".manualhive-note-3-0.tmp"), b"").unwrap();
        symlink(&outside, p.join("w/failed/link")).unwrap();
        let root = open_root(&p.join("w")).unwrap();
        assert_eq!(sweep_temp_notes(&root, "failed").unwrap(), 2);
        assert_eq!(sweep_temp_notes(&root, "processed").unwrap(), 1);
        assert_eq!(sweep_temp_notes(&root, "missing").unwrap(), 0);
        assert_eq!(temp_notes(&p.join("w/failed")), 0);
        assert!(p.join("w/failed/a.pdf.reason.txt").exists());
        // Nothing behind a link is touched.
        assert!(outside.join(".manualhive-note-3-0.tmp").exists());
    }

    #[test]
    fn names_run_out() {
        let names: Vec<String> = candidates("a.pdf").take(3).collect();
        assert_eq!(names, ["a.pdf", "a (2).pdf", "a (3).pdf"]);
        assert_eq!(candidates("a.pdf").count(), MAX_NAMES as usize);
        assert_eq!(candidates("README").nth(1).unwrap(), "README (2)");

        // Every name taken: an error, and the file stays where it is.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("processed")).unwrap();
        for n in candidates("a.pdf") {
            std::fs::write(p.join("processed").join(n), b"").unwrap();
        }
        std::fs::write(p.join("a.pdf"), b"new").unwrap();
        let root = open_root(p).unwrap();
        let err = move_into(
            &root,
            Path::new("a.pdf"),
            "processed",
            None,
            id_of(&p.join("a.pdf")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("already holds"), "{err}");
        assert_eq!(std::fs::read(p.join("a.pdf")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(p.join("processed/a (9999).pdf")).unwrap(),
            b""
        );
    }

    #[test]
    fn a_replaced_or_vanished_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let root = open_root(p).unwrap();
        std::fs::write(p.join("a.pdf"), b"scanned").unwrap();
        let scanned = id_of(&p.join("a.pdf"));
        // Replaced (another inode) after the import read it.
        std::fs::write(p.join("x"), b"newer").unwrap();
        std::fs::rename(p.join("x"), p.join("a.pdf")).unwrap();
        let moved = move_into(&root, Path::new("a.pdf"), "failed", Some("why"), scanned).unwrap();
        assert_eq!(moved, None);
        assert_eq!(std::fs::read(p.join("a.pdf")).unwrap(), b"newer");
        assert!(!p.join("failed").exists(), "nothing written");
        // Gone.
        std::fs::remove_file(p.join("a.pdf")).unwrap();
        assert_eq!(
            move_into(&root, Path::new("a.pdf"), "processed", None, scanned).unwrap(),
            None
        );
        // A link put in its place is not moved either.
        symlink("/etc/hostname", p.join("a.pdf")).unwrap();
        assert_eq!(
            move_into(&root, Path::new("a.pdf"), "processed", None, scanned).unwrap(),
            None
        );
    }

    #[test]
    fn notes_are_complete_or_absent() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let root = open_root(p).unwrap();
        let long = "x".repeat(200_000);
        std::fs::write(p.join("a.txt"), b"a").unwrap();
        let to = mv(&root, p, "a.txt", "failed", Some(&long))
            .unwrap()
            .unwrap();
        let note = p.join(format!("{}.reason.txt", to.display()));
        assert_eq!(std::fs::read_to_string(note).unwrap(), long);
        assert_eq!(temp_notes(&p.join("failed")), 0);

        // When the move fails, neither the note nor its temporary file stays.
        for n in candidates("b.txt") {
            std::fs::write(p.join("failed").join(n), b"").unwrap();
        }
        std::fs::write(p.join("b.txt"), b"b").unwrap();
        assert!(mv(&root, p, "b.txt", "failed", Some("why")).is_err());
        assert_eq!(temp_notes(&p.join("failed")), 0);
        let notes = std::fs::read_dir(p.join("failed"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".reason.txt"))
            .count();
        assert_eq!(notes, 1, "only a.txt's note");
    }

    #[test]
    fn listing_never_follows_links() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("w/sub")).unwrap();
        std::fs::write(p.join("w/a.pdf"), b"a").unwrap();
        symlink(p.join("w/sub"), p.join("w/link")).unwrap();
        let root = open_root(&p.join("w")).unwrap();
        let mut got: Vec<(String, FileType)> = list(&root)
            .unwrap()
            .into_iter()
            .map(|(n, st)| (n, FileType::from_raw_mode(st.st_mode)))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            [
                ("a.pdf".to_owned(), FileType::RegularFile),
                ("link".to_owned(), FileType::Symlink),
                ("sub".to_owned(), FileType::Directory),
            ]
        );
        let st = statat(&root, "a.pdf", AtFlags::SYMLINK_NOFOLLOW).unwrap();
        assert_eq!(
            mtime(&st),
            std::fs::metadata(p.join("w/a.pdf"))
                .unwrap()
                .modified()
                .ok()
        );
    }
}
