//! Cleaning of text extracted from PDFs and OCR.
//!
//! PDFium marks a hyphen at a soft line break with U+0002 (and some PDFs
//! carry U+00AD SOFT HYPHEN); shown as is, they appear as `⌧` or nothing
//! ("ordnungsge⌧mäßen"). [`clean_text`] joins the word halves at such a
//! marker (dropping the line break after it), removes other control
//! characters except newline and tab, drops non-characters (U+FFFE/U+FFFF),
//! turns symbol-font bullets in the Private Use Area into "•" and drops
//! the rest of the Private Use Areas, and normalizes to NFC, so the stored page text, the search index and
//! the snippets all see the same clean words.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Version of the cleanup rules; stored text cleaned with an older version
/// is cleaned again at startup (see `manualhive_db::pages::clean_stored`).
pub const TEXT_CLEAN_VERSION: i64 = 2;

/// FrameMaker book slug lines printed on proofs: "UB61G0G0.book Page 1
/// Tuesday, July 8, 2014 5:05 PM", "A5-yoko_Blank.fm Page 1 Thursday,
/// December 8, 2011 2:18 PM". Sometimes glued to the previous word
/// ("verurUB61G0G0.book …"): a leading lowercase run is kept.
static SLUG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(\p{Ll}*)[A-Z0-9][\w\-]*\.(?:book|fm) +Page +\d+ +\p{L}+day, +\p{L}+\.? +\d{1,2}, +\d{4} +\d{1,2}:\d{2}(?: *[AP]M)?",
    )
    .expect("valid regex")
});

/// Glyph-name junk from broken font encodings: "/K59/K41/K4D/K41". Only
/// PDF glyph-name shapes (an uppercase letter and two hex digits, `/uniXXXX`,
/// `/gNN`), three or more in a row, and only where the run starts a word
/// (after a line start, whitespace or "("), so "M6/M8/M10/M12" or
/// "T20/T25/T30" stay. The character before the run is kept (`$1`).
static GLYPH_NAMES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)(^|[\s(])(?:/(?:[A-Z][0-9A-F]{2}|uni[0-9A-Fa-f]{4}|g\d{1,5})){3,}\b")
        .expect("valid regex")
});

/// Removes page noise (see [`SLUG`], [`GLYPH_NAMES`]) and the blank lines
/// it leaves.
fn strip_noise(s: &str) -> Cow<'_, str> {
    let has_slug = (s.contains(".book") || s.contains(".fm")) && SLUG.is_match(s);
    let has_glyphs = s.contains('/') && GLYPH_NAMES.is_match(s);
    if !has_slug && !has_glyphs {
        return Cow::Borrowed(s);
    }
    let mut out: Cow<'_, str> = Cow::Borrowed(s);
    if has_slug {
        out = Cow::Owned(SLUG.replace_all(&out, "$1").into_owned());
    }
    if has_glyphs {
        out = Cow::Owned(GLYPH_NAMES.replace_all(&out, "$1").into_owned());
    }
    // Lines that held only noise go.
    let mut kept: Vec<&str> = Vec::new();
    for (orig, line) in s.lines().zip(out.lines()) {
        if line.trim().is_empty() && !orig.trim().is_empty() {
            continue;
        }
        kept.push(line);
    }
    let mut joined = kept.join("\n");
    if s.ends_with('\n') {
        joined.push('\n');
    }
    Cow::Owned(joined)
}

/// PDFium's marker for a hyphen at a line break.
pub const PDFIUM_HYPHEN: char = '\u{2}';
/// SOFT HYPHEN: an invisible hyphenation point.
pub const SOFT_HYPHEN: char = '\u{AD}';

/// True for the characters [`clean_text`] treats as a hyphenation point.
pub fn is_hyphen_marker(c: char) -> bool {
    c == PDFIUM_HYPHEN || c == SOFT_HYPHEN
}

/// True for Unicode format characters (general category Cf) that can
/// disguise text: bidi overrides and isolates (U+202A–U+202E,
/// U+2066–U+2069), marks (U+200E/U+200F, U+061C), zero-width and invisible
/// operators, tag characters and the like. ZERO WIDTH (NON-)JOINER
/// (U+200C/U+200D) are allowed: emoji sequences and several scripts need
/// them, and they cannot reorder text.
pub fn is_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Whether `s` holds a [format control](is_format_control).
pub fn has_format_control(s: &str) -> bool {
    s.chars().any(is_format_control)
}

/// Bullets of symbol fonts (Wingdings, Symbol) that PDFs map into the
/// Private Use Area: shown as a box unless the font is installed.
fn symbol_bullet(c: char) -> bool {
    matches!(
        c,
        '\u{F06C}' | '\u{F0A7}' | '\u{F0B7}' | '\u{F0D8}' | '\u{F0FC}'
    )
}

/// Private Use Area characters: U+E000–U+F8FF and planes 15 and 16.
fn is_private_use(c: char) -> bool {
    matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFF}')
}

fn is_junk(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || c == '\u{FFFE}'
        || c == '\u{FFFF}'
        || (is_private_use(c) && !symbol_bullet(c))
}

/// Cleans extracted text (see the module docs). Returns the input unchanged
/// (borrowed) when there is nothing to do.
pub fn clean_text(s: &str) -> Cow<'_, str> {
    let dirty = s
        .chars()
        .any(|c| is_hyphen_marker(c) || is_junk(c) || symbol_bullet(c));
    let joined: Cow<'_, str> = if dirty {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if is_hyphen_marker(c) {
                // Join the halves: skip a line break (and spaces) right after it.
                while chars
                    .peek()
                    .is_some_and(|&n| n == '\r' || n == '\n' || n == ' ' || n == '\t')
                {
                    chars.next();
                }
            } else if c == '\r' {
                // CR LF and lone CR become LF.
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            } else if symbol_bullet(c) {
                out.push('•');
            } else if !is_junk(c) {
                out.push(c);
            }
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(s)
    };
    let joined = match strip_noise(&joined) {
        Cow::Borrowed(_) => joined,
        Cow::Owned(o) => Cow::Owned(o),
    };
    let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    match nfc.normalize(&joined) {
        Cow::Borrowed(_) => joined,
        Cow::Owned(o) => Cow::Owned(o),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_controls_are_found() {
        for bad in [
            "a\u{202E}b",
            "\u{2066}x",
            "\u{200F}",
            "x\u{FEFF}",
            "\u{E0041}",
            "\u{200B}",
        ] {
            assert!(has_format_control(bad), "{bad:?}");
        }
        for ok in [
            "plain",
            "Zeile\nzwei\tTab",
            "👨\u{200D}👩",
            "می\u{200C}خواهم",
            "Ελληνικά",
        ] {
            assert!(!has_format_control(ok), "{ok:?}");
        }
    }

    #[test]
    fn joins_hyphenated_words_and_drops_controls() {
        assert_eq!(
            clean_text("ordnungsge\u{2}\r\nmäßen Kupplungshe\u{2}bel"),
            "ordnungsgemäßen Kupplungshebel"
        );
        assert_eq!(clean_text("Brems\u{AD}flüssigkeit"), "Bremsflüssigkeit");
        assert_eq!(clean_text("Brems\u{AD}\nflüssigkeit"), "Bremsflüssigkeit");
        assert_eq!(clean_text("a\u{1}b\u{7f}c\u{85}d\u{FFFE}e"), "abcde");
        // Newlines and tabs stay; CR LF becomes LF.
        assert_eq!(
            clean_text("Zeile 1\r\nZeile 2\tx\r"),
            "Zeile 1\nZeile 2\tx\n"
        );
        // NFC: a + combining diaeresis becomes ä.
        assert_eq!(clean_text("Ma\u{308}rz"), "März");
        assert!(matches!(clean_text("plain text"), Cow::Borrowed(_)));
        assert!(matches!(clean_text("a/b and 1.5 fm"), Cow::Borrowed(_)));
    }

    #[test]
    fn framemaker_slugs_and_glyph_names_are_removed() {
        assert_eq!(
            clean_text("UB61G0G0.book Page 1 Tuesday, July 8, 2014 5:05 PM\nVORWORT\nText"),
            "VORWORT\nText"
        );
        assert_eq!(
            clean_text("A5-yoko_Blank.fm Page 1 Thursday, December 8, 2011 2:18 PM\n"),
            "\n"
        );
        assert_eq!(
            clean_text(
                "Das Einatmen von Kohlenmonoxid verurUB61G0G0.book Page 2 Tuesday, July 8, 2014 5:05 PM\nsacht"
            ),
            "Das Einatmen von Kohlenmonoxid verur\nsacht"
        );
        assert_eq!(clean_text("Hallo /K59/K41/K4D/K41/K48 Welt"), "Hallo  Welt");
        assert_eq!(clean_text("(/uni00E4/uni00F6/uni00FC)"), "()");
        assert_eq!(clean_text("a /g12/g7/g345 b"), "a  b");
        // Real text with slashes stays.
        for keep in [
            "Schrauben M6/M8/M10/M12",
            "Torx T20/T25/T30/T40",
            "WM14/WM16/WM18/WM20",
        ] {
            assert_eq!(clean_text(keep), keep);
        }
        assert_eq!(clean_text("/K59/K41/K4D\nWelt"), "Welt");
        // Paths and ordinary slashes stay.
        assert_eq!(clean_text("XJ6N/XJ6NA und/oder"), "XJ6N/XJ6NA und/oder");
        assert_eq!(
            clean_text("Kinder/Personen/Haustiere A/B/C/D"),
            "Kinder/Personen/Haustiere A/B/C/D"
        );
    }

    #[test]
    fn symbol_font_bullets_become_bullets_and_private_use_goes() {
        assert_eq!(
            clean_text("\u{F06C} Es verhindert \u{F0B7} a \u{F0A7} b \u{F0D8} c \u{F0FC} d"),
            "• Es verhindert • a • b • c • d"
        );
        assert_eq!(
            clean_text("x\u{E000}y\u{F8FF}z\u{F0000}\u{10FFFD}!"),
            "xyz!"
        );
        // Neighbours of the ranges stay.
        assert_eq!(clean_text("\u{D7FB}\u{FB01}"), "\u{D7FB}\u{FB01}");
    }
}
