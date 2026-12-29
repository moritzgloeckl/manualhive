//! Safe, portable file and directory names for the readable mirror and the
//! export, built from user-provided text (location, device and document
//! names).
//!
//! Every path segment is sanitised on its own, so no name can add a
//! separator, climb out with `..`, hide itself with a leading dot or hit a
//! reserved Windows device name; names are capped in length. Collisions
//! within a directory are resolved deterministically and case-insensitively
//! (`Manual.pdf`, `Manual (2).pdf`, ...), because the tree may be copied to
//! a case-insensitive file system (Windows, macOS, a FAT USB stick).

use std::collections::HashSet;

/// Longest directory name (bytes, UTF-8).
pub const MAX_DIR_BYTES: usize = 100;
/// Longest file stem (bytes, UTF-8), before " (n)" and the extension.
pub const MAX_STEM_BYTES: usize = 100;

/// Characters Windows (and therefore a USB stick) does not allow, plus both
/// separators.
const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Windows device names, reserved with any extension (`CON.pdf`).
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// One safe path segment from `raw`: control characters dropped, forbidden
/// characters replaced by `_`, whitespace collapsed, no leading dots, no
/// trailing dots or spaces, at most `max_bytes` bytes, not a reserved device
/// name; `fallback` when nothing is left.
/// Names are composed (NFC), so "ü" is one name whatever keyboard or file
/// it came from, also after a file system or WebDAV server composed it.
pub fn segment(raw: &str, fallback: &str, max_bytes: usize) -> String {
    let raw = &*icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(raw);
    let mut s = String::with_capacity(raw.len());
    let mut space = false;
    for c in raw.chars() {
        if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}') {
            // Control and bidi/zero-width characters would make names
            // ambiguous or invisible; a line break still separates words.
            if c == '\n' || c == '\t' || c == '\r' {
                space = !s.is_empty();
            }
            continue;
        }
        if c.is_whitespace() {
            space = !s.is_empty();
            continue;
        }
        if space {
            s.push(' ');
            space = false;
        }
        s.push(if FORBIDDEN.contains(&c) { '_' } else { c });
    }
    let mut s = trim_edges(&s).to_owned();
    if s.len() > max_bytes {
        let mut cut = max_bytes;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s = trim_edges(&s).to_owned();
    }
    if s.is_empty() {
        return fallback.to_owned();
    }
    if is_reserved(&s) {
        s.insert(0, '_');
    }
    s
}

/// Strips leading dots/spaces (no hidden files, no `.`/`..`) and trailing
/// dots/spaces (Windows drops them silently).
fn trim_edges(s: &str) -> &str {
    s.trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
}

fn is_reserved(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end();
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base))
}

/// Names claimed in one directory (compared case-insensitively).
#[derive(Debug, Default)]
pub struct Claimed {
    taken: HashSet<String>,
}

impl Claimed {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserves an exact name (e.g. `device.json`) before the others.
    pub fn reserve(&mut self, name: &str) {
        self.taken.insert(name.to_lowercase());
    }

    /// `name`, or the first free `name (2)`, `name (3)`, ... (already
    /// sanitised segments only).
    pub fn dir(&mut self, name: &str) -> String {
        self.file(name, "")
    }

    /// `stem.ext`, or the first free `stem (2).ext`, ... (`ext` without the
    /// dot; empty for none).
    pub fn file(&mut self, stem: &str, ext: &str) -> String {
        let join = |stem: &str| {
            if ext.is_empty() {
                stem.to_owned()
            } else {
                format!("{stem}.{ext}")
            }
        };
        let mut candidate = join(stem);
        let mut n = 2;
        while !self.taken.insert(candidate.to_lowercase()) {
            candidate = join(&format!("{stem} ({n})"));
            n += 1;
        }
        candidate
    }
}

/// The file extension for a stored file's MIME type.
pub fn extension(mime: &str) -> &'static str {
    match mime {
        "application/pdf" => "pdf",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/tiff" => "tif",
        // Link documents become small HTML pages; snapshots are HTML.
        "text/uri-list" | "text/html" => "html",
        _ => "bin",
    }
}

/// The readable stem of a document: its title, else its original file name
/// without the extension; an extension matching `ext` is dropped from a
/// title too ("Manual.pdf" → "Manual").
pub fn document_stem(title: Option<&str>, original_filename: &str, ext: &str) -> String {
    let raw = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(original_filename);
    let lower = raw.to_lowercase();
    let mut stem = raw;
    for e in [ext, "pdf", "jpg", "jpeg", "png", "webp", "tif", "tiff"] {
        let suffix = format!(".{e}");
        if lower.ends_with(&suffix) && raw.len() > suffix.len() {
            stem = &raw[..raw.len() - suffix.len()];
            break;
        }
    }
    segment(stem, "Document", MAX_STEM_BYTES)
}

/// Percent-encodes one path segment for a relative URL (`href`): everything
/// but RFC 3986 unreserved characters, so `#`, `?`, `%` and spaces in a name
/// cannot change the link's meaning.
pub fn url_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Escapes text for HTML element content and quoted attribute values.
pub fn html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_cannot_traverse_or_hide() {
        assert_eq!(segment("..", "x", 100), "x");
        assert_eq!(segment(".", "x", 100), "x");
        assert_eq!(segment("../../etc/passwd", "x", 100), "_.._etc_passwd");
        assert_eq!(segment("..\\..\\win.ini", "x", 100), "_.._win.ini");
        assert_eq!(segment("/abs/path", "x", 100), "_abs_path");
        assert_eq!(segment(".hidden", "x", 100), "hidden");
        assert_eq!(segment("a\0b\nc\u{7f}", "x", 100), "ab c");
        assert_eq!(segment("a\u{202e}fdp.exe", "x", 100), "afdp.exe");
        assert_eq!(segment("  Kitchen   sink  ", "x", 100), "Kitchen sink");
        assert_eq!(segment("trailing... ", "x", 100), "trailing");
        assert_eq!(segment("C:/x?*<>|\"", "x", 100), "C__x______");
        assert_eq!(segment("   ", "fallback", 100), "fallback");
        for s in ["..", "a/b", "a\\b", "a\0", ".", "/"] {
            let out = segment(s, "x", 100);
            assert!(!out.contains(['/', '\\', '\0']) && out != ".." && out != ".");
        }
    }

    #[test]
    fn reserved_windows_names_are_prefixed() {
        assert_eq!(segment("CON", "x", 100), "_CON");
        assert_eq!(segment("nul.pdf", "x", 100), "_nul.pdf");
        assert_eq!(segment("Com1", "x", 100), "_Com1");
        assert_eq!(segment("Console", "x", 100), "Console");
        assert_eq!(document_stem(Some("aux"), "a.pdf", "pdf"), "_aux");
    }

    #[test]
    fn names_are_composed() {
        assert_eq!(segment("Ku\u{308}che", "x", 100), "K\u{fc}che");
    }

    #[test]
    fn length_is_capped_on_a_char_boundary() {
        let s = segment(&"é".repeat(200), "x", 101);
        assert_eq!(s.len(), 100);
        assert!(s.chars().all(|c| c == 'é'));
        let s = segment(&format!("{}. tail", "a".repeat(99)), "x", 100);
        assert_eq!(s, "a".repeat(99));
    }

    #[test]
    fn collisions_are_case_insensitive_and_deterministic() {
        let mut c = Claimed::new();
        c.reserve("device.json");
        assert_eq!(c.file("Device", "json"), "Device (2).json");
        assert_eq!(c.file("Manual", "pdf"), "Manual.pdf");
        assert_eq!(c.file("manual", "pdf"), "manual (2).pdf");
        assert_eq!(c.file("MANUAL", "pdf"), "MANUAL (3).pdf");
        assert_eq!(c.dir("Kitchen"), "Kitchen");
        assert_eq!(c.dir("kitchen"), "kitchen (2)");
    }

    #[test]
    fn document_stems() {
        assert_eq!(document_stem(Some("Manual.PDF"), "x.pdf", "pdf"), "Manual");
        assert_eq!(document_stem(None, "scan 01.jpeg", "jpg"), "scan 01");
        assert_eq!(document_stem(Some("  "), ".pdf", "pdf"), "pdf");
        assert_eq!(document_stem(None, "", "pdf"), "Document");
        assert_eq!(extension("image/tiff"), "tif");
    }

    #[test]
    fn urls_and_html_are_escaped() {
        assert_eq!(url_segment("a b#c?d%e/é"), "a%20b%23c%3Fd%25e%2F%C3%A9");
        assert_eq!(
            html("<script>alert('x')</script> & \"q\""),
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;q&quot;"
        );
    }
}
