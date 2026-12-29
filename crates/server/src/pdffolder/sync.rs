//! Makes a folder somewhere else (a [`Target`]) hold the PDF folder.
//!
//! The target may hold other people's files too, so Manual Hive keeps a
//! list of what it wrote there ([`LIST`], in the target itself) and touches
//! nothing else:
//!
//! * a file is on the list *before* it is written, so an interrupted run
//!   knows its own half-written file;
//! * a file already at a wanted path that is not on the list is left alone
//!   and reported, unless it is byte for byte the wanted one;
//! * only listed files are removed, after everything new is in place, and
//!   folders only when they are empty.
//!
//! Three situations stop a run until the admin confirms ([`Pause`]),
//! because going on could fill or empty the wrong folder: the list
//! disappeared (an unmounted share looks like an empty folder), the list
//! belongs to another Manual Hive or cannot be read, and most files would
//! be removed at once (a database restored from an old backup).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{Entry, Plan};

/// The list of written files, in the target's top folder.
pub const LIST: &str = ".manualhive-sync.json";
const LIST_NOTE: &str = "The files Manual Hive keeps in this folder. Leave this list here: \
    without it Manual Hive cannot tell its files from yours.";
/// Largest list read.
pub(super) const MAX_LIST_BYTES: u64 = 32 * 1024 * 1024;
/// The list is saved at least this often during a run.
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// Failures in a row that end a run (the target is gone, not the file).
const MAX_FAILURES_IN_A_ROW: usize = 5;
/// Removing more files than this, and more than half of them, needs a
/// confirmation.
const MASS_REMOVAL: usize = 10;
/// Paths named in a report.
const MAX_NAMED: usize = 20;

/// Why a run waits for the admin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pause {
    /// Written before, and now the list is gone.
    ListMissing,
    /// The list is another Manual Hive's.
    OtherLibrary,
    /// The list cannot be read.
    ListDamaged,
    /// Most files would be removed.
    MassRemoval,
}

/// Why a run ended early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Waits for a confirmation; nothing was changed.
    Paused(Pause, String),
    /// This one file could not be handled (only from [`Target`]).
    File(String),
    /// The target cannot be used now.
    Stop(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Paused(_, m) | Error::File(m) | Error::Stop(m) => f.write_str(m),
        }
    }
}

/// A place the folder is written to. Paths are `/`-separated and checked
/// ([`safe_path`]) before they get here.
pub(super) trait Target {
    /// The list, `None` when there is none.
    async fn list(&self) -> Result<Option<Vec<u8>>, Error>;
    async fn save_list(&self, bytes: Vec<u8>) -> Result<(), Error>;
    /// The sizes of those of `paths` that exist (`u64::MAX` for something
    /// that is not a plain file).
    async fn sizes(&self, paths: &[&str]) -> Result<HashMap<String, u64>, Error>;
    /// The SHA-256 of an existing file (lowercase hex).
    async fn sha256(&self, path: &str) -> Result<String, Error>;
    /// Writes the file, replacing one that is there; makes its folders.
    async fn put(&self, path: &str, entry: &Entry) -> Result<(), Error>;
    /// Removes the file (`size`: as it was written). A missing one is fine.
    async fn remove(&self, path: &str, size: u64) -> Result<(), Error>;
    /// Removes the folder when it is empty.
    async fn remove_empty_dir(&self, dir: &str) -> Result<(), Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Written {
    sha256: String,
    size: u64,
    /// `false`: about to be written, or written halfway.
    done: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct List {
    note: String,
    /// The Manual Hive the files belong to.
    library: String,
    files: BTreeMap<String, Written>,
}

/// What a run did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Files in place after the run.
    pub files: usize,
    pub written: usize,
    pub removed: usize,
    /// Stored files that are missing on the server.
    pub missing: usize,
    /// Files of other people at a path Manual Hive wanted.
    pub conflicts: usize,
    /// Files that could not be written or removed.
    pub failed: usize,
    /// Some of the conflicts and failures, each with its reason.
    pub problems: Vec<String>,
}

impl Report {
    fn problem(&mut self, path: &str, why: &str) {
        if self.problems.len() < MAX_NAMED {
            self.problems.push(format!("{path}: {why}"));
        }
    }
}

/// How a run goes about it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Options<'a> {
    /// This Manual Hive's id.
    pub library: &'a str,
    /// The target was written to before.
    pub started: bool,
    /// Look at every file, not only at the list.
    pub verify: bool,
    /// The admin confirmed a [`Pause`].
    pub confirmed: bool,
}

/// Whether `path` can be one Manual Hive wrote: plain segments, none
/// hidden. A list is a file anybody can edit.
fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|s| {
            !s.is_empty()
                && !s.starts_with('.')
                && !s.chars().any(|c| c.is_control() || matches!(c, '\\' | ':'))
        })
}

/// Makes `target` hold `plan`.
pub(super) async fn run<T: Target>(
    target: &T,
    plan: &Plan,
    opts: Options<'_>,
) -> Result<Report, Error> {
    let stored = read_list(target, opts).await?;
    let mut job = Job {
        target,
        library: opts.library,
        list: stored.clone().unwrap_or_default(),
        stored,
        saved: Instant::now(),
        report: Report::default(),
    };
    let out = job.sync(plan, opts).await;
    // Also after an error: what was written is ours.
    let saved = match &out {
        Err(Error::Paused(..)) => Ok(()),
        _ => job.save_changes().await,
    };
    out?;
    saved?;
    job.report.files = job.list.values().filter(|w| w.done).count();
    Ok(job.report)
}

/// The list as it is stored; `None` when a new one is to be started.
async fn read_list<T: Target>(
    target: &T,
    opts: Options<'_>,
) -> Result<Option<BTreeMap<String, Written>>, Error> {
    let pause = |why: Pause, msg: String| {
        if opts.confirmed {
            // Starting over with an empty list: identical files are taken
            // over, anything else is left alone.
            Ok(None)
        } else {
            Err(Error::Paused(why, msg))
        }
    };
    let Some(bytes) = target.list().await? else {
        return if opts.started {
            pause(
                Pause::ListMissing,
                format!(
                    "the folder no longer has the list {LIST}. Is the drive or share still \
                     connected? Go on only if the folder is the right one"
                ),
            )
        } else {
            Ok(None)
        };
    };
    let Ok(list) = serde_json::from_slice::<List>(&bytes) else {
        return pause(
            Pause::ListDamaged,
            format!("the list {LIST} in the folder cannot be read"),
        );
    };
    if list.library != opts.library {
        return pause(
            Pause::OtherLibrary,
            "the folder is kept up to date by another Manual Hive".into(),
        );
    }
    Ok(Some(
        list.files
            .into_iter()
            .filter(|(p, _)| safe_path(p))
            .collect(),
    ))
}

struct Job<'a, T> {
    target: &'a T,
    library: &'a str,
    list: BTreeMap<String, Written>,
    /// The list as the target has it.
    stored: Option<BTreeMap<String, Written>>,
    saved: Instant,
    report: Report,
}

impl<T: Target> Job<'_, T> {
    async fn save(&mut self) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(&List {
            note: LIST_NOTE.to_owned(),
            library: self.library.to_owned(),
            files: self.list.clone(),
        })
        .map_err(|e| Error::Stop(e.to_string()))?;
        self.target.save_list(bytes).await?;
        self.stored = Some(self.list.clone());
        self.saved = Instant::now();
        Ok(())
    }

    async fn save_changes(&mut self) -> Result<(), Error> {
        if self.stored.as_ref() == Some(&self.list) {
            return Ok(());
        }
        self.save().await
    }

    async fn save_sometimes(&mut self) -> Result<(), Error> {
        if self.saved.elapsed() >= SAVE_EVERY {
            self.save().await?;
        }
        Ok(())
    }

    async fn sync(&mut self, plan: &Plan, opts: Options<'_>) -> Result<(), Error> {
        let obsolete: Vec<String> = self
            .list
            .keys()
            .filter(|p| !plan.contains_key(*p))
            .cloned()
            .collect();
        if !opts.confirmed {
            let wanted: HashSet<&str> = plan.values().map(|e| e.sha256.as_str()).collect();
            // Renamed and moved files are still wanted.
            let gone = obsolete
                .iter()
                .filter(|p| !wanted.contains(self.list[*p].sha256.as_str()))
                .count();
            if gone > MASS_REMOVAL && gone * 2 > self.list.len() {
                return Err(Error::Paused(
                    Pause::MassRemoval,
                    format!(
                        "{gone} of the {} files in the folder are no longer in the library and \
                         would be removed",
                        self.list.len()
                    ),
                ));
            }
        }

        // "manual.pdf" → "Manual.pdf": one file where case does not count,
        // so the old one goes before the new one is looked for.
        let folded: HashSet<String> = plan.keys().map(|p| p.to_lowercase()).collect();
        let (first, last): (Vec<_>, Vec<_>) = obsolete
            .into_iter()
            .partition(|p| folded.contains(&p.to_lowercase()));
        self.remove(&first).await?;

        let to_write = self.files_to_write(plan, opts.verify).await?;
        for path in &to_write {
            let e = &plan[path];
            self.list.insert(
                path.clone(),
                Written {
                    sha256: e.sha256.clone(),
                    size: e.size,
                    done: false,
                },
            );
        }
        self.save_changes().await?;

        let mut in_a_row = 0;
        for path in &to_write {
            match self.target.put(path, &plan[path]).await {
                Ok(()) => {
                    in_a_row = 0;
                    self.report.written += 1;
                    if let Some(w) = self.list.get_mut(path) {
                        w.done = true;
                    }
                }
                Err(Error::File(why)) => {
                    in_a_row += 1;
                    self.report.failed += 1;
                    self.report.problem(path, &why);
                    if in_a_row >= MAX_FAILURES_IN_A_ROW {
                        return Err(Error::Stop(format!("{path}: {why}")));
                    }
                }
                Err(e) => return Err(e),
            }
            self.save_sometimes().await?;
        }
        // A copy only goes when its replacement (a new name) is in place.
        if self.report.failed == 0 {
            self.remove(&last).await?;
        }
        Ok(())
    }

    /// The planned paths that need writing.
    async fn files_to_write(&mut self, plan: &Plan, verify: bool) -> Result<Vec<String>, Error> {
        let known = |list: &BTreeMap<String, Written>, path: &str, e: &Entry| {
            list.get(path)
                .is_some_and(|w| w.done && w.sha256 == e.sha256)
        };
        let look: Vec<&str> = plan
            .iter()
            .filter(|(p, e)| verify || !known(&self.list, p, e))
            .map(|(p, _)| p.as_str())
            .collect();
        if look.is_empty() {
            return Ok(Vec::new());
        }
        let sizes = self.target.sizes(&look).await?;
        let mut out = Vec::new();
        for path in look {
            let e = &plan[path];
            let there = sizes.get(path).copied();
            if known(&self.list, path, e) && there == Some(e.size) {
                continue;
            }
            if let Some(size) = there.filter(|_| !self.list.contains_key(path)) {
                // Not ours. The same file is taken over.
                let same = size == e.size
                    && match self.target.sha256(path).await {
                        Ok(sha) => sha == e.sha256,
                        Err(Error::File(_)) => false,
                        Err(e) => return Err(e),
                    };
                if same {
                    self.list.insert(
                        path.to_owned(),
                        Written {
                            sha256: e.sha256.clone(),
                            size,
                            done: true,
                        },
                    );
                } else {
                    self.report.conflicts += 1;
                    self.report
                        .problem(path, "another file with this name is already there");
                }
                continue;
            }
            if !e.path.is_file() {
                tracing::warn!(
                    id = e.id,
                    "stored file missing; not copied to the PDF folder"
                );
                self.report.missing += 1;
                continue;
            }
            out.push(path.to_owned());
        }
        Ok(out)
    }

    async fn remove(&mut self, paths: &[String]) -> Result<(), Error> {
        let mut dirs = BTreeSet::new();
        for path in paths {
            let size = self.list.get(path).map_or(0, |w| w.size);
            match self.target.remove(path, size).await {
                Ok(()) => {
                    self.report.removed += 1;
                    self.list.remove(path);
                    let mut p = path.as_str();
                    while let Some((dir, _)) = p.rsplit_once('/') {
                        dirs.insert(dir.to_owned());
                        p = dir;
                    }
                }
                Err(Error::File(why)) => {
                    self.report.failed += 1;
                    self.report.problem(path, &why);
                }
                Err(e) => return Err(e),
            }
            self.save_sometimes().await?;
        }
        // Deepest first.
        for dir in dirs.iter().rev() {
            match self.target.remove_empty_dir(dir).await {
                Ok(()) | Err(Error::File(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_cannot_name_paths_outside() {
        for ok in ["Kitchen/Bosch SMS/Manual.pdf", "Inbox/a.b.pdf"] {
            assert!(safe_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "a/./b",
            "a/.ssh",
            "a\\b",
            "C:/x",
            "a/b\n",
            ".manualhive-sync.json",
        ] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
