//! Document titles: which PDF metadata titles mean something, a title
//! suggestion from the first page, the title shown when none was set, and a
//! safe download file name.
//!
//! The web shows, in order: the document's own `title`; else a meaningful
//! PDF metadata title ([`meaningful_meta_title`]); else "{device} – {doc
//! type}" when linked; else the file name without its extension (see
//! `docTitle` in web/src/lib/titles.ts). The server has no device context
//! for downloads, so [`display_title`] skips the device step.

/// Titles authoring tools write when the author typed none.
const JUNK_TITLES: &[&str] = &[
    "untitled",
    "untitled document",
    "no title",
    "notitle",
    "title",
    "titel",
    "ohne titel",
    "sans titre",
    "unknown",
    "document",
    "dokument",
    "default",
    "new document",
    "neues dokument",
    "presentation",
    "powerpoint presentation",
    "powerpoint-präsentation",
    "pdf",
    "print",
    "none",
    "null",
];

/// Prefixes of titles derived from a file by a printer driver or converter.
const JUNK_PREFIXES: &[&str] = &[
    "microsoft word - ",
    "microsoft powerpoint - ",
    "microsoft excel - ",
    "untitled-",
];

/// File extensions that betray a title that is just a file name.
const FILE_EXTENSIONS: &[&str] = &[
    ".pdf", ".doc", ".docx", ".indd", ".qxd", ".qxp", ".fm", ".ps", ".txt", ".rtf", ".odt", ".xls",
    ".xlsx", ".ppt", ".pptx", ".ai", ".eps", ".tif", ".tiff", ".jpg", ".png", ".htm", ".html",
];

fn file_stem(filename: &str) -> &str {
    match filename.rfind('.') {
        Some(i) if i > 0 => &filename[..i],
        _ => filename,
    }
}

fn comparable(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The PDF metadata title when it means something: not empty, not a
/// placeholder ("Untitled", "Microsoft Word - …", "Dokument1"), not the file
/// name, not a file name of its own, not only digits and punctuation.
pub fn meaningful_meta_title(title: &str, filename: &str) -> Option<String> {
    let t = crate::clean_text(title);
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = t.to_lowercase();
    if t.chars().count() < 3 || t.chars().count() > 200 {
        return None;
    }
    if JUNK_TITLES.contains(&lower.as_str())
        || JUNK_PREFIXES.iter().any(|p| lower.starts_with(p))
        || FILE_EXTENSIONS.iter().any(|e| lower.ends_with(e))
    {
        return None;
    }
    // "Dokument1", "Document 12", "untitled 3".
    let without_digits = lower.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
    if without_digits.len() < lower.len() && JUNK_TITLES.contains(&without_digits) {
        return None;
    }
    let letters = t.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2 {
        return None;
    }
    let key = comparable(&t);
    if key == comparable(filename) || key == comparable(file_stem(filename)) {
        return None;
    }
    Some(t)
}

/// A title guessed from the first page: the first line that looks like a
/// heading (3–80 characters, mostly letters, not a sentence, not a page
/// number or a copyright line).
pub fn heading_title(text: &str) -> Option<String> {
    for line in text.lines().take(15) {
        let l = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let n = l.chars().count();
        if !(3..=80).contains(&n) {
            continue;
        }
        let letters = l.chars().filter(|c| c.is_alphabetic()).count();
        if letters * 2 < n {
            continue;
        }
        let lower = l.to_lowercase();
        if lower.starts_with("©")
            || lower.starts_with("copyright")
            || lower.starts_with("page ")
            || lower.starts_with("seite ")
            || lower.starts_with("www.")
            || lower.starts_with("http")
            || l.ends_with('.') && l.split_whitespace().count() > 3
        {
            continue;
        }
        return Some(l);
    }
    None
}

/// Words that name a kind of document ("Gebrauchsanleitung", "manual").
const DOC_WORDS: &[&str] = &[
    "anleitung",
    "anweisung",
    "handbuch",
    "manual",
    "instructions",
    "guide",
    "datenblatt",
    "datasheet",
    "notice",
    "emploi",
    "istruzioni",
    "handleiding",
];

/// A document-type phrase in `line`: "Gebrauchs- und Aufstellanleitung",
/// "Instructions for use", "Mode d'emploi" (the word with a [`DOC_WORDS`]
/// stem, with "X- und"/"X- and" before it and "for …" after it).
fn doc_phrase(line: &str) -> Option<String> {
    let toks: Vec<&str> = line.split_whitespace().collect();
    let i = toks.iter().position(|t| {
        let l = t.to_lowercase();
        DOC_WORDS.iter().any(|w| l.contains(w))
    })?;
    let mut start = i;
    while start >= 2
        && matches!(
            toks[start - 1].to_lowercase().as_str(),
            "und" | "and" | "&" | "/" | "oder" | "or" | "et"
        )
        && toks[start - 2].ends_with('-')
    {
        start -= 2;
    }
    if start >= 1 && toks[start - 1].eq_ignore_ascii_case("mode") {
        start -= 1;
    }
    let mut end = i + 1;
    if toks
        .get(end)
        .is_some_and(|t| t.eq_ignore_ascii_case("for") || t.eq_ignore_ascii_case("de"))
        && toks.get(end + 1).is_some()
    {
        end += 2;
    }
    let phrase = toks[start..end]
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    (phrase.chars().count() >= 5 && phrase.chars().count() <= 60).then(|| uncap(&phrase))
}

/// "BEDIENUNGSANLEITUNG" → "Bedienungsanleitung", "OWNER'S MANUAL" →
/// "Owner's manual"; mixed-case text is kept.
fn uncap(s: &str) -> String {
    if s.chars().any(char::is_lowercase) {
        return s.to_string();
    }
    let lower = s.to_lowercase();
    let mut c = lower.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Outline entries that are front matter, not the product.
const FRONT_MATTER: &[&str] = &[
    "vorwort",
    "foreword",
    "preface",
    "introduction",
    "einleitung",
    "inhalt",
    "inhaltsverzeichnis",
    "contents",
    "table of contents",
    "index",
    "stichwortverzeichnis",
    "sommaire",
    "avant-propos",
];

pub(crate) fn is_front_matter(t: &str) -> bool {
    let l = t.to_lowercase();
    FRONT_MATTER
        .iter()
        .any(|f| l == *f || l.starts_with(&format!("{f} ")))
}

/// A title to suggest for a new document, best effort, never the file
/// name: a meaningful PDF metadata title; else "{brand} {model} {document
/// phrase}" ("Yamaha XJ6N Bedienungsanleitung") when a model is known, or
/// "{brand} {subject} – {document phrase}" ("Siemens Waschmaschine –
/// Gebrauchs- und Aufstellanleitung") built from the outline (cleaned
/// titles in document order: the first short one that is not front matter
/// and is on the first page is the subject) and a document-type phrase in the outline or on the
/// first page; else the first page's heading.
pub fn suggest_title(
    meta_title: Option<&str>,
    filename: &str,
    outline: &[String],
    first_page: &str,
    brand: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    if let Some(t) = meta_title.and_then(|m| meaningful_meta_title(m, filename)) {
        return Some(t);
    }
    let phrase = outline
        .iter()
        .take(30)
        .map(String::as_str)
        .chain(first_page.lines().take(30))
        .find_map(doc_phrase);
    let stem = file_stem(filename);
    let not_file =
        |t: &String| comparable(t) != comparable(stem) && comparable(t) != comparable(filename);
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        let mut parts: Vec<&str> = brand.into_iter().collect();
        parts.push(m);
        if let Some(p) = &phrase {
            parts.push(p);
        }
        if brand.is_some() || phrase.is_some() {
            return Some(parts.join(" ")).filter(not_file);
        }
    }
    let cover = first_page.to_lowercase();
    let subject = outline.iter().take(5).find(|t| {
        let words = t.split_whitespace().count();
        !is_front_matter(t)
            && cover.contains(&t.to_lowercase())
            && (1..=4).contains(&words)
            && t.chars().filter(|c| c.is_alphabetic()).count() >= 4
            && !t.contains(['!', ':', '.', '/'])
            && doc_phrase(t).is_none()
            && !t.chars().any(|c| c.is_ascii_digit())
    });
    let mut head: Vec<&str> = Vec::new();
    if let Some(b) = brand
        && !subject.is_some_and(|s| s.to_lowercase().contains(&b.to_lowercase()))
    {
        head.push(b);
    }
    if let Some(s) = subject {
        head.push(s);
    }
    let composed = match (&phrase, subject) {
        (Some(p), _) if head.is_empty() => Some(p.clone()),
        (Some(p), _) => Some(format!("{} – {p}", head.join(" "))),
        (None, Some(_)) => Some(head.join(" ")),
        (None, None) => None,
    };
    composed
        .or_else(|| heading_title(first_page))
        .filter(not_file)
}

/// The title of a document without device context: its own title, else a
/// meaningful metadata title, else the file name without its extension.
pub fn display_title(title: Option<&str>, meta_title: Option<&str>, filename: &str) -> String {
    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        return t.to_string();
    }
    if let Some(t) = meta_title.and_then(|m| meaningful_meta_title(m, filename)) {
        return t;
    }
    let stem = file_stem(filename).trim();
    if stem.is_empty() {
        filename.to_string()
    } else {
        stem.to_string()
    }
}

/// Longest download file name (characters, without the extension).
const MAX_NAME: usize = 120;

/// A file name for downloading a document called `title`: characters that
/// are not allowed in file names on common systems become spaces, runs of
/// whitespace collapse, leading/trailing dots and spaces go, the name is
/// cut to 120 characters, and `ext` (e.g. "pdf") is appended unless the
/// title already ends with it. An empty result becomes "document".
pub fn download_filename(title: &str, ext: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut name = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let suffix = format!(".{}", ext.to_ascii_lowercase());
    if !ext.is_empty() && name.to_lowercase().ends_with(&suffix) {
        name.truncate(name.len() - suffix.len());
    }
    let mut name: String = name.chars().take(MAX_NAME).collect();
    name = name
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    if name.is_empty() {
        name = "document".into();
    }
    if ext.is_empty() {
        name
    } else {
        format!("{name}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junk_metadata_titles_are_ignored() {
        let f = "KM5260_manual.pdf";
        for junk in [
            "",
            "  ",
            "Untitled",
            "untitled document",
            "Microsoft Word - BA_KM5260.doc",
            "KM5260_manual",
            "km5260 manual",
            "KM5260_manual.pdf",
            "Dokument1",
            "Document 12",
            "BA_123.indd",
            "12345-67",
            "\u{2}\u{2}",
        ] {
            assert_eq!(meaningful_meta_title(junk, f), None, "{junk:?}");
        }
        assert_eq!(
            meaningful_meta_title("  Instructions  for use\u{7} KM 5260 ", f).as_deref(),
            Some("Instructions for use KM 5260")
        );
    }

    #[test]
    fn heading_is_first_title_like_line() {
        assert_eq!(
            heading_title("12\n\nOperating Instructions\nDishwasher SMV 4").as_deref(),
            Some("Operating Instructions")
        );
        assert_eq!(
            heading_title(
                "www.example.com\nRead this manual before you use the machine.\nGebrauchsanweisung"
            )
            .as_deref(),
            Some("Gebrauchsanweisung")
        );
        assert_eq!(heading_title("1 2 3\n---"), None);
    }

    #[test]
    fn suggested_title_is_built_from_brand_outline_and_phrase() {
        // A Siemens manual: "untitled" metadata, a junk heading ("Register")
        // and an outline starting with the device and the contents heading.
        let outline: Vec<String> = [
            "Waschmaschine",
            "WM..N...",
            "Ihre neue Waschmaschine",
            "Darstellungsregeln",
            ": Warnung!",
            "Inhaltsverzeichnisde Gebrauchs- und Aufstellanleitung",
        ]
        .map(String::from)
        .to_vec();
        let page1 = "Register\nyour\nproduct\nonline\nWaschmaschine\nWM..N...";
        assert_eq!(
            suggest_title(
                Some("untitled"),
                "9001322947_A.pdf",
                &outline,
                page1,
                Some("Siemens"),
                None
            )
            .as_deref(),
            Some("Siemens Waschmaschine – Gebrauchs- und Aufstellanleitung")
        );
        assert_eq!(
            suggest_title(
                None,
                "x.pdf",
                &[],
                "Dishwasher\nInstructions for use\nSMV4",
                Some("Bosch"),
                None
            )
            .as_deref(),
            Some("Bosch – Instructions for use")
        );
        assert_eq!(
            suggest_title(
                Some("Kaffeevollautomat EQ.6"),
                "x.pdf",
                &outline,
                page1,
                None,
                None
            )
            .as_deref(),
            Some("Kaffeevollautomat EQ.6")
        );
        // A Yamaha manual: model from the cover, phrase in capitals.
        let outline: Vec<String> = ["VORWORT", "KENNZEICHNUNG WICHTIGER HINWEISE", "INHALT"]
            .map(String::from)
            .to_vec();
        let page1 = "DIC183\nXJ6N\nXJ6NA\nBEDIENUNGSANLEITUNG\nB61-28199-G0\nBitte lesen Sie";
        assert_eq!(
            suggest_title(
                Some(""),
                "pb6128199g0g.pdf",
                &outline,
                page1,
                Some("Yamaha"),
                Some("XJ6N")
            )
            .as_deref(),
            Some("Yamaha XJ6N Bedienungsanleitung")
        );
        // Without a model, front matter is no subject.
        assert_eq!(
            suggest_title(None, "pb.pdf", &outline, page1, Some("Yamaha"), None).as_deref(),
            Some("Yamaha – Bedienungsanleitung")
        );
        // Only a heading; never the file name.
        assert_eq!(
            suggest_title(None, "a.pdf", &[], "Quick Start", None, None).as_deref(),
            Some("Quick Start")
        );
        assert_eq!(
            suggest_title(None, "Quick_Start.pdf", &[], "Quick Start", None, None),
            None
        );
    }

    #[test]
    fn display_title_falls_back() {
        assert_eq!(
            display_title(Some("Kaffee"), Some("X Y"), "a.pdf"),
            "Kaffee"
        );
        assert_eq!(
            display_title(Some(" "), Some("Bedienungsanleitung"), "a.pdf"),
            "Bedienungsanleitung"
        );
        assert_eq!(
            display_title(None, Some("Untitled"), "manual_v2.pdf"),
            "manual_v2"
        );
        assert_eq!(display_title(None, None, ".pdf"), ".pdf");
    }

    #[test]
    fn download_names_are_safe() {
        assert_eq!(
            download_filename("Kaffeevollautomat – Bedienung", "pdf"),
            "Kaffeevollautomat – Bedienung.pdf"
        );
        assert_eq!(
            download_filename("a/b:c*d?\"e\"<f>|g\\h\u{1}", "pdf"),
            "a b c d e f g h.pdf"
        );
        assert_eq!(download_filename("manual.PDF", "pdf"), "manual.pdf");
        assert_eq!(download_filename(" ... ", "pdf"), "document.pdf");
        assert_eq!(
            download_filename("../../etc/passwd", "pdf"),
            "etc passwd.pdf"
        );
        let long = "x".repeat(300);
        assert_eq!(download_filename(&long, "pdf").chars().count(), 124);
        assert_eq!(download_filename("photo", "jpg"), "photo.jpg");
    }
}
