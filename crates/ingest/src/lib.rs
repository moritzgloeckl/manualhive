//! Manual Hive ingest pipeline: a persistent job queue with per-document and
//! per-page stages ([`pipeline`]), PDFium text/word-box extraction, bookmarks
//! and rendering ([`pdf`]), image-to-PDF wrapping ([`imagewrap`]) and test
//! fixtures generated in code ([`fixtures`]), OCR with the tesseract CLI
//! ([`ocr`]), language detection ([`lang`]) and error-code extraction
//! (rules in `manualhive_core::codes`).
//!
//! This module also locates the external tools the pipeline depends on: the
//! PDFium shared library and the `tesseract` CLI.

pub mod binder;
pub mod cheatsheet;
pub mod claimsummary;
pub mod codecards;
pub mod figures;
pub mod fixtures;
pub mod imagewrap;
pub mod labelsheet;
pub mod lang;
pub mod nameplate;
pub mod ocr;
pub mod pdf;
pub mod pdfwrite;
pub mod pipeline;
pub mod slimprint;
pub mod words;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub use pipeline::{Ingest, IngestConfig, Stage};

/// Errors of the ingest pipeline.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error("{0}")]
    PdfiumUnavailable(String),
    /// The PDF cannot be processed (damaged, encrypted, unsupported).
    #[error("{0}")]
    Pdf(String),
    /// The image cannot be decoded or is too large.
    #[error("{0}")]
    Image(String),
    #[error("the document has {pages} pages; at most {limit} are supported")]
    TooManyPages { pages: usize, limit: usize },
    /// OCR failed or timed out.
    #[error("{0}")]
    Ocr(String),
    #[error("processing crashed: {0}")]
    Panic(String),
    /// The pipeline is stopping; the work was abandoned (the job goes back
    /// to the queue).
    #[error("processing was stopped")]
    Stopped,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] manualhive_db::DbError),
}

impl IngestError {
    /// Whether another attempt may succeed (transient I/O or database
    /// trouble); problems with the file itself are final.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            IngestError::Io(_) | IngestError::Db(_) | IngestError::PdfiumUnavailable(_)
        )
    }
}

impl From<manualhive_db::rusqlite::Error> for IngestError {
    fn from(e: manualhive_db::rusqlite::Error) -> Self {
        IngestError::Db(e.into())
    }
}

/// Environment variable with an explicit path to `libpdfium.so` (or its directory).
pub const ENV_PDFIUM: &str = "MANUALHIVE_PDFIUM";

/// Platform file name of the PDFium shared library.
pub const PDFIUM_LIB_NAME: &str = if cfg!(target_os = "macos") {
    "libpdfium.dylib"
} else if cfg!(target_os = "windows") {
    "pdfium.dll"
} else {
    "libpdfium.so"
};

/// Candidate locations for the PDFium library, in priority order:
/// 1. `MANUALHIVE_PDFIUM` (a file, or a directory containing the library),
/// 2. next to the executable (and its `lib/` subdirectory),
/// 3. `.deps/pdfium/lib/` below `search_root` and its ancestors (dev checkout).
pub fn pdfium_candidates(
    env_value: Option<&OsStr>,
    exe_dir: Option<&Path>,
    search_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(v) = env_value.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        if p.is_dir() {
            out.push(p.join(PDFIUM_LIB_NAME));
        } else {
            out.push(p);
        }
    }
    if let Some(dir) = exe_dir {
        out.push(dir.join(PDFIUM_LIB_NAME));
        out.push(dir.join("lib").join(PDFIUM_LIB_NAME));
    }
    if let Some(root) = search_root {
        for dir in root.ancestors() {
            out.push(
                dir.join(".deps")
                    .join("pdfium")
                    .join("lib")
                    .join(PDFIUM_LIB_NAME),
            );
        }
    }
    out
}

/// Finds the PDFium library using the process environment, the executable location
/// and the current directory. Returns `None` if it is not installed.
pub fn find_pdfium() -> Option<PathBuf> {
    let env = std::env::var_os(ENV_PDFIUM);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    pdfium_candidates(env.as_deref(), exe_dir.as_deref(), cwd.as_deref())
        .into_iter()
        .find(|p| p.is_file())
}

/// Finds an executable called `name` on `PATH`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Path of the `tesseract` CLI, if installed.
pub fn find_tesseract() -> Option<PathBuf> {
    find_on_path("tesseract")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_comes_first() {
        let c = pdfium_candidates(
            Some(OsStr::new("/opt/x/libpdfium.so")),
            Some(Path::new("/usr/bin")),
            None,
        );
        assert_eq!(c[0], PathBuf::from("/opt/x/libpdfium.so"));
        assert_eq!(c[1], Path::new("/usr/bin").join(PDFIUM_LIB_NAME));
    }

    #[test]
    fn env_dir_is_joined_and_empty_env_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let c = pdfium_candidates(Some(tmp.path().as_os_str()), None, None);
        assert_eq!(c, vec![tmp.path().join(PDFIUM_LIB_NAME)]);
        assert!(pdfium_candidates(Some(OsStr::new("")), None, None).is_empty());
    }

    #[test]
    fn deps_dir_found_in_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_dir = tmp.path().join(".deps/pdfium/lib");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::write(lib_dir.join(PDFIUM_LIB_NAME), b"stub").unwrap();
        let nested = tmp.path().join("crates/ingest");
        std::fs::create_dir_all(&nested).unwrap();
        let found = pdfium_candidates(None, None, Some(&nested))
            .into_iter()
            .find(|p| p.is_file());
        assert_eq!(found, Some(lib_dir.join(PDFIUM_LIB_NAME)));
    }

    #[test]
    fn find_on_path_finds_sh() {
        // `sh` exists on every Unix CI runner; skip elsewhere.
        if cfg!(unix) {
            assert!(find_on_path("sh").is_some());
        }
        assert!(find_on_path("definitely-not-a-real-binary-mh").is_none());
    }
}
