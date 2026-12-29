//! Content-addressed file store layout and file-type detection.
//!
//! Every stored original lives at `<data>/store/sha256/<first two hex>/<sha256>`
//! (lowercase hex). The path is derived from the hash alone, never from a
//! user-supplied name, and stored files are never modified.

use std::path::{Path, PathBuf};

/// Lowercase-hex SHA-256 check (64 characters of `0-9a-f`).
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Path of the stored file for `sha256` under `store_dir`, or `None` when the
/// hash is not 64 lowercase hex characters.
pub fn path_for(store_dir: &Path, sha256: &str) -> Option<PathBuf> {
    is_sha256_hex(sha256).then(|| store_dir.join("sha256").join(&sha256[..2]).join(sha256))
}

/// A file type Manual Hive accepts, recognised by its magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Jpeg,
    Png,
    Webp,
    Tiff,
}

impl FileKind {
    pub const fn mime(self) -> &'static str {
        match self {
            FileKind::Pdf => "application/pdf",
            FileKind::Jpeg => "image/jpeg",
            FileKind::Png => "image/png",
            FileKind::Webp => "image/webp",
            FileKind::Tiff => "image/tiff",
        }
    }
}

/// Bytes [`sniff`] needs to see (fewer is fine for short files).
pub const SNIFF_LEN: usize = 1024;

/// Detects the file type from the first bytes of a file. PDF readers accept
/// a `%PDF-` header anywhere in the first KiB, so that is accepted here too.
pub fn sniff(head: &[u8]) -> Option<FileKind> {
    if head.starts_with(b"\xFF\xD8\xFF") {
        Some(FileKind::Jpeg)
    } else if head.starts_with(b"\x89PNG\r\n\x1A\n") {
        Some(FileKind::Png)
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some(FileKind::Webp)
    } else if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        Some(FileKind::Tiff)
    } else if head[..head.len().min(SNIFF_LEN)]
        .windows(5)
        .any(|w| w == b"%PDF-")
    {
        Some(FileKind::Pdf)
    } else {
        None
    }
}

/// A safe display name for an uploaded file: the last path component (either
/// separator), without control characters, at most 255 bytes; `fallback` when
/// nothing is left. Only ever stored as metadata, never used as a path.
pub fn clean_filename(name: &str, fallback: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    let mut out = String::new();
    for c in trimmed.chars() {
        if out.len() + c.len_utf8() > 255 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let sha = "ab".repeat(32);
        assert_eq!(
            path_for(Path::new("/d/store"), &sha).unwrap(),
            PathBuf::from(format!("/d/store/sha256/ab/{sha}"))
        );
        assert_eq!(path_for(Path::new("/d"), "../../etc/passwd"), None);
        assert_eq!(path_for(Path::new("/d"), &"AB".repeat(32)), None);
    }

    #[test]
    fn magic_bytes() {
        assert_eq!(sniff(b"%PDF-1.7\n..."), Some(FileKind::Pdf));
        assert_eq!(sniff(b"\n\n  %PDF-1.4"), Some(FileKind::Pdf));
        assert_eq!(sniff(b"\xFF\xD8\xFF\xE0\0\x10JFIF"), Some(FileKind::Jpeg));
        assert_eq!(sniff(b"\x89PNG\r\n\x1A\n\0\0"), Some(FileKind::Png));
        assert_eq!(sniff(b"RIFF\x24\0\0\0WEBPVP8 "), Some(FileKind::Webp));
        assert_eq!(sniff(b"RIFF\x24\0\0\0WAVEfmt "), None);
        assert_eq!(sniff(b"II*\0\x08\0\0\0"), Some(FileKind::Tiff));
        assert_eq!(sniff(b"MM\0*\0\0\0\x08"), Some(FileKind::Tiff));
        assert_eq!(sniff(b"<html><script>"), None);
        assert_eq!(sniff(b""), None);
        let mut late = vec![b' '; SNIFF_LEN];
        late.extend_from_slice(b"%PDF-1.4");
        assert_eq!(sniff(&late), None);
        assert_eq!(FileKind::Pdf.mime(), "application/pdf");
    }

    #[test]
    fn filenames() {
        assert_eq!(
            clean_filename("../../etc/passwd.pdf", "upload"),
            "passwd.pdf"
        );
        assert_eq!(
            clean_filename("C:\\Users\\a\\manual.pdf", "upload"),
            "manual.pdf"
        );
        assert_eq!(clean_filename("..", "upload"), "upload");
        assert_eq!(clean_filename("dir/", "upload"), "upload");
        assert_eq!(clean_filename("a\nb\0.pdf", "upload"), "ab.pdf");
        assert_eq!(clean_filename(".hidden.pdf", "upload"), "hidden.pdf");
        assert_eq!(clean_filename(&"é".repeat(300), "x").len(), 254);
    }
}
