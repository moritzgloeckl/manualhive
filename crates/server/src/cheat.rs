//! Cheat sheets: a one-page quick reference per device with its key
//! functions, error codes, maintenance and consumables, each line linked to
//! the manual page it comes from.
//!
//! The sheet is built on demand from its sources ([`build`]), so it follows
//! every change of them; what editors did to its lines (their own wording,
//! hidden lines, approvals of AI text) is stored per line key
//! ([`manualhive_db::cheat_sheets`]) and applied on top. A line whose
//! source text changed since is marked stale; the editor's wording stays.
//!
//! Sources, each line needing a source page that exists in one of the
//! device's manuals (receipts and warranty papers are never sources). The
//! pages are read, folded and tokenised once per build ([`PageIndex`]); a
//! page found by a name or a number is never a table of contents or an
//! index ([`looks_like_toc`]), and a line with no such page is left out:
//! - **codes**: the device's code cards as readers see them today (not
//!   hidden: confirmed cards and untouched rule suggestions; for LAN
//!   guests not those of a document hidden from them, as on `/codes`); a
//!   card's page must show the code (the page's found codes or its words),
//!   else the first page of the device's manuals that does; a code on no
//!   page is left out;
//! - **maintenance**: tasks with their manual page, else the first page
//!   that names the task: the whole phrase, and for a one-word title
//!   (`Filter`) only on a page about care, maintenance or parts;
//! - **consumables**: the first page with the part number in whole words
//!   (else the name, as for tasks);
//! - **key functions**: symbol legends of figures an editor approved or
//!   edited (reader-visible text; keyed by figure and symbol) and the
//!   AI's key functions ([`crate::ai::cheat`]) whose quote still stands on
//!   their page. Both only while AI and the `cheat_sheets` feature are on
//!   (off, the sheet holds confirmed data only).
//!
//! Safety: AI-written text reaches a reader's sheet, PDF or
//! binder only when it is reader-visible already (approved or edited
//! figures) or an editor approved exactly that text (or wrote their own)
//! in the cheat-sheet editor ([`Line::reader_visible`]). LAN guests get no
//! AI-derived line at all (AI rule 7).

use std::collections::{HashMap, HashSet};

use manualhive_core::{DocType, normalize_code, normalize_model};
use manualhive_db::cheat_sheets::{self, Edit};
use manualhive_db::code_cards::{self, CardStatus};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{DbError, ai_figures, consumables, devices, documents, maintenance};
use serde::Serialize;

use crate::ai::extract::find_quote;
use crate::ai::grounding::fold;

/// Most lines per section (in the app; the PDF shows fewer).
pub const MAX_LINES: usize = 40;
/// Longest label and text of a line (characters).
const MAX_LABEL_CHARS: usize = 120;
const MAX_TEXT_CHARS: usize = 500;
/// Most figure legend entries taken as key functions.
const MAX_LEGEND_LINES: usize = 12;

/// Who the sheet is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// Every line, with its review state.
    Editor,
    /// Reader-visible lines only (also what every PDF and binder prints).
    Reader,
    /// A LAN guest: no AI-derived line at all.
    Guest,
}

/// The sections, in sheet order.
pub const SECTIONS: [&str; 4] = ["functions", "codes", "maintenance", "consumables"];

/// Where a line comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Card,
    Task,
    Part,
    /// An approved or edited figure's symbol legend.
    Figure,
    /// The AI's key functions.
    Ai,
}

/// The review state of a line (editors only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Review {
    /// The text the sources give now.
    pub generated: String,
    pub reader_visible: bool,
    pub hidden: bool,
    /// The editor's own wording is shown.
    pub edited: bool,
    /// An editor approved the current AI text.
    pub approved: bool,
    /// AI text that waits for an editor's approval.
    pub needs_approval: bool,
    /// The source text changed since the edit or approval.
    pub stale: bool,
    /// A code card nobody confirmed yet (a rule suggestion).
    pub unconfirmed: bool,
}

/// One line of the sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    /// Stable across rebuilds (edits are stored under it).
    pub key: String,
    pub label: String,
    pub text: String,
    pub document_id: i64,
    pub page_no: i64,
    pub document_title: String,
    pub source: Source,
    /// The text was written by AI (labelled in the UI).
    pub ai: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Section {
    pub id: &'static str,
    pub lines: Vec<Line>,
    /// Lines left out past [`MAX_LINES`].
    pub more: usize,
}

/// A device's cheat sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sheet {
    pub device_id: i64,
    pub name: String,
    /// "Bosch SMV4HCX48E".
    pub subtitle: String,
    pub sections: Vec<Section>,
    /// Editors only: what editors did to lines that are no longer on the
    /// sheet (their source went, or the AI renamed a symbol or function),
    /// so a hidden line or an editor's wording never vanishes unseen.
    /// Kept until an editor discards it; a line that comes
    /// back under the same key gets its edit again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub orphans: Vec<Orphan>,
}

/// An editor's change to a line that is not on the sheet any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Orphan {
    pub key: String,
    /// What the key names: `code`, `task`, `part`, `figure`, `function`.
    pub kind: &'static str,
    /// The code, symbol or function name the key holds (folded), if any.
    pub name: String,
    /// The editor's own wording.
    pub text: Option<String>,
    pub hidden: bool,
    pub approved: bool,
    /// The generated text when the edit was made.
    pub base_text: String,
    pub edited_at: i64,
}

/// What a line key names, and the name it holds.
fn key_kind(key: &str) -> (&'static str, String) {
    let (kind, rest) = key.split_once(':').unwrap_or(("", key));
    match kind {
        "code" => ("code", rest.to_owned()),
        "task" => ("task", String::new()),
        "part" => ("part", String::new()),
        "fig" => (
            "figure",
            rest.split_once(':')
                .map(|(_, s)| s)
                .unwrap_or("")
                .to_owned(),
        ),
        "fn" => ("function", rest.to_owned()),
        _ => ("other", String::new()),
    }
}

/// Whether the line `key` is AI-derived (a figure legend or an AI key
/// function).
pub fn ai_derived_key(key: &str) -> bool {
    key.starts_with("fig:") || key.starts_with("fn:")
}

impl Sheet {
    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.sections.iter().flat_map(|s| s.lines.iter())
    }
}

fn cap(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// A line before edits are applied.
struct Raw {
    section: &'static str,
    key: String,
    label: String,
    text: String,
    document_id: i64,
    page_no: i64,
    source: Source,
    unconfirmed: bool,
}

/// The device's manuals: id → title (receipts, warranty papers and the
/// documents in `hidden` left out).
fn manuals(
    conn: &Connection,
    device_id: i64,
    hidden: &HashSet<i64>,
) -> Result<Vec<(i64, String)>, DbError> {
    let mut out = Vec::new();
    for (id, pages) in cheat_sheets::device_documents(conn, device_id)? {
        if hidden.contains(&id) || pages == 0 {
            continue;
        }
        let d = documents::get(conn, id)?;
        if matches!(d.doc_type, DocType::Receipt | DocType::Warranty) {
            continue;
        }
        let title = manualhive_core::display_title(d.title.as_deref(), None, &d.original_filename);
        out.push((id, title));
    }
    Ok(out)
}

/// The words of `text` as code windows see them: split on white space,
/// punctuation trimmed from both ends.
fn code_tokens(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|t| !t.is_empty())
        .collect()
}

/// Longest run of letters and digits (summed over a window's words) that
/// can still be a code: longer windows are not normalized at all.
const MAX_CODE_WINDOW_CHARS: usize = 24;

/// The first character a normalized code of `text` starts with
/// ([`normalize_code`] keeps ASCII letters and digits, upper case; the
/// error words `Fehler`/`Error` become `ERR`).
fn code_initial(text: &str) -> Option<char> {
    text.chars()
        .find(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
}

/// Calls `f` with the normalized code of each run of one to three words of
/// `toks` short enough to be a code (and, with `initials`, starting with
/// one of them); stops when `f` returns `true`.
fn code_windows(
    toks: &[&str],
    initials: Option<&HashSet<char>>,
    mut f: impl FnMut(String) -> bool,
) -> bool {
    for i in 0..toks.len() {
        if let Some(set) = initials
            && !code_initial(toks[i]).is_some_and(|c| set.contains(&c))
        {
            continue;
        }
        let mut len = 0;
        for n in 1..=3 {
            let Some(run) = toks.get(i..i + n) else {
                break;
            };
            len += run[n - 1]
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .count();
            if len > MAX_CODE_WINDOW_CHARS {
                break;
            }
            if f(normalize_code(&run.join(" "))) {
                return true;
            }
        }
    }
    false
}

/// Whether `text` shows the code `key` (one to three words that normalize
/// to it).
#[cfg(test)]
fn text_has_code(text: &str, key: &str) -> bool {
    code_windows(&code_tokens(text), None, |k| k == key)
}

/// Letters and digits only, upper case (part numbers: `00 611 857`).
fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

/// The letter-and-digit words of `text`, upper case (`Part no. 00 611
/// 857` → `PART`, `NO`, `00`, `611`, `857`).
fn alnum_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().flat_map(char::to_uppercase).collect())
        .collect()
}

/// Whether consecutive whole words of `toks` spell the part number `pn`
/// (compact): `00 611 857` and `00611857` match `00611857`, `100611857`
/// does not.
fn has_part_number(toks: &[String], pn: &str) -> bool {
    (0..toks.len()).any(|i| {
        let mut rest = pn;
        for t in &toks[i..] {
            match rest.strip_prefix(t.as_str()) {
                Some("") => return true,
                Some(r) => rest = r,
                None => return false,
            }
        }
        false
    })
}

/// Folded words too common to tell what a page is about (EN/DE/FR/IT/NL).
#[rustfmt::skip]
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "your", "you", "from", "into", "off", "all", "any",
    "der", "die", "das", "und", "mit", "den", "dem", "des", "ein", "eine", "fur", "vom", "zum", "zur",
    "les", "des", "une", "pour", "avec", "aux", "par", "sur",
    "il", "lo", "gli", "una", "per", "con", "del", "della", "dei",
    "het", "een", "van", "voor", "met", "aan",
];

/// Folded words that mark a page about care, maintenance or parts
/// (EN/DE/FR/IT/NL): a one-word name (`Filter`) only counts on such a page.
#[rustfmt::skip]
const MAINTENANCE_CUES: &[&str] = &[
    "clean", "cleaning", "maintenance", "care", "descale", "descaling", "replace", "replacing",
    "replacement", "change", "spare", "part", "parts", "accessory", "accessories", "order",
    "every", "monthly", "weekly", "yearly", "annually", "service", "consumable", "consumables",
    "wartung", "pflege", "reinigen", "reinigung", "entkalken", "ersetzen", "austauschen",
    "wechseln", "ersatzteil", "ersatzteile", "zubehor", "monatlich", "jahrlich", "alle",
    "entretien", "nettoyer", "nettoyage", "detartrer", "detartrage", "remplacer",
    "remplacement", "piece", "pieces", "accessoire", "accessoires", "chaque",
    "manutenzione", "pulire", "pulizia", "decalcificare", "sostituire", "ricambio", "ricambi",
    "accessorio", "accessori", "ogni",
    "onderhoud", "ontkalken", "vervangen", "onderdeel", "onderdelen", "elke",
];

/// Folded words that head a table of contents.
const TOC_HEADINGS: &[&str] = &[
    "contents",
    "table of contents",
    "index",
    "inhalt",
    "inhaltsverzeichnis",
    "sommaire",
    "table des matieres",
    "indice",
    "sommario",
    "inhoud",
    "inhoudsopgave",
];

/// Printed page numbers a table of contents may name past the document's
/// own page count (covers and inserts left out of the PDF).
const TOC_PAGE_SLACK: u32 = 4;

/// The page number a table-of-contents line ends in: its last word, a
/// number of at most four digits no higher than the document's `pages`
/// (+ [`TOC_PAGE_SLACK`]).
fn toc_page_number(line: &str, pages: u32) -> Option<u32> {
    let last = line.split_whitespace().next_back()?;
    let last = last.trim_start_matches(['.', '…']).trim_end_matches('.');
    let n = (!last.is_empty() && last.len() <= 4)
        .then(|| last.parse::<u32>().ok())
        .flatten()?;
    (n >= 1 && n <= pages.saturating_add(TOC_PAGE_SLACK)).then_some(n)
}

/// Whether `text` (a page of a document of `pages` pages) looks like a
/// table of contents or an index: dot leaders that end in a page number,
/// or most lines ending in a rising page number. A number above the
/// document's page count is no page number (a table of programme
/// durations or temperatures is no table of contents), nor is a leader
/// that leads to words (a list of display messages).
fn looks_like_toc(text: &str, pages: u32) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    let leaders = lines
        .iter()
        .filter(|l| {
            (l.contains("....") || l.contains(". . .") || l.contains("…"))
                && toc_page_number(l, pages).is_some()
        })
        .count();
    // Lines ending in a page number after some words, and how many of
    // those numbers go up (a table of specifications does not).
    let numbers: Vec<u32> = lines
        .iter()
        .filter_map(|l| {
            let n = toc_page_number(l, pages)?;
            let mut words = l.split_whitespace().rev();
            words.next()?;
            words
                .any(|w| w.chars().any(char::is_alphabetic))
                .then_some(n)
        })
        .collect();
    let rising = numbers.windows(2).filter(|w| w[1] >= w[0]).count();
    let numbered = if numbers.len() >= 2 && rising * 5 >= (numbers.len() - 1) * 4 {
        numbers.len()
    } else {
        0
    };
    let headed = lines
        .iter()
        .take(3)
        .any(|l| TOC_HEADINGS.contains(&fold(l).as_str()));
    leaders >= 3 || (numbered >= 5 && numbered * 2 >= lines.len()) || (headed && numbered >= 3)
}

/// The content words of a folded name (not stop words, three letters or
/// more).
fn content_words(folded: &str) -> usize {
    folded
        .split(' ')
        .filter(|w| w.chars().count() >= 3 && !STOP_WORDS.contains(w))
        .count()
}

/// One page of the device's manuals, read and prepared once per build.
struct IndexedPage {
    document_id: i64,
    page_no: i64,
    text: String,
    /// ` folded words `, for whole-phrase matches.
    folded: String,
    /// Upper-case letter-and-digit words, for part numbers.
    alnum: Vec<String>,
    /// A table of contents or an index: never a line's source by name.
    toc: bool,
    /// Names care, maintenance or parts.
    cue: bool,
}

/// The pages of the device's manuals, each read, folded and tokenised once
/// per build ([`PageIndex::load`]); code windows of the page texts are
/// normalized only when a card needs them, once for all cards.
struct PageIndex {
    pages: Vec<IndexedPage>,
    at: HashMap<(i64, i64), usize>,
    /// Found codes (normalized) → their pages, in document and page order.
    found: HashMap<String, Vec<(i64, i64)>>,
}

impl PageIndex {
    fn load(conn: &Connection, docs: &[i64]) -> Result<Self, DbError> {
        let mut pages = Vec::new();
        let mut at = HashMap::new();
        let all = cheat_sheets::pages(conn, docs)?;
        // Each document's page count (its highest page number).
        let mut counts: HashMap<i64, u32> = HashMap::new();
        for (d, p, _) in &all {
            let c = counts.entry(*d).or_default();
            *c = (*c).max(u32::try_from(*p).unwrap_or(u32::MAX));
        }
        for (document_id, page_no, text) in all {
            let f = fold(&text);
            let cue = f.split(' ').any(|w| MAINTENANCE_CUES.contains(&w));
            at.insert((document_id, page_no), pages.len());
            pages.push(IndexedPage {
                document_id,
                page_no,
                toc: looks_like_toc(&text, counts.get(&document_id).copied().unwrap_or(0)),
                alnum: alnum_tokens(&text),
                folded: format!(" {f} "),
                cue,
                text,
            });
        }
        let mut found: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
        for (d, p, key) in cheat_sheets::page_codes(conn, docs)? {
            found.entry(key).or_default().push((d, p));
        }
        Ok(Self { pages, at, found })
    }

    fn page(&self, document_id: i64, page_no: i64) -> Option<&IndexedPage> {
        self.at
            .get(&(document_id, page_no))
            .map(|&i| &self.pages[i])
    }

    fn exists(&self, document_id: i64, page_no: i64) -> bool {
        self.at.contains_key(&(document_id, page_no))
    }

    /// Whether page `page_no` of `doc` shows the code `key` (its found
    /// codes or its words).
    fn has_code(&self, doc: i64, page_no: i64, key: &str) -> bool {
        self.found
            .get(key)
            .is_some_and(|ps| ps.contains(&(doc, page_no)))
            || self
                .page(doc, page_no)
                .is_some_and(|p| code_windows(&code_tokens(&p.text), None, |k| k == key))
    }

    /// The first page (not a table of contents) among the pages where
    /// the code `key` was found.
    fn found_page(&self, key: &str) -> Option<(i64, i64)> {
        self.found.get(key).and_then(|ps| {
            ps.iter()
                .find(|&&(d, p)| self.page(d, p).is_some_and(|x| !x.toc))
                .copied()
        })
    }

    /// The first page (document, then page order; not a table of
    /// contents) whose words show each of `keys`, in one pass over the
    /// pages.
    fn first_pages_with_codes(&self, keys: &HashSet<String>) -> HashMap<String, (i64, i64)> {
        let mut out: HashMap<String, (i64, i64)> = HashMap::new();
        if keys.is_empty() {
            return out;
        }
        // Only windows that can normalize to one of the keys: the same
        // first character (`F`/`E` for the error words).
        let mut initials: HashSet<char> = keys.iter().filter_map(|k| code_initial(k)).collect();
        if keys.iter().any(|k| k.starts_with("ERR")) {
            initials.extend(['E', 'F']);
        }
        for p in self.pages.iter().filter(|p| !p.toc) {
            code_windows(&code_tokens(&p.text), Some(&initials), |k| {
                if keys.contains(&k) && !out.contains_key(&k) {
                    out.insert(k, (p.document_id, p.page_no));
                }
                out.len() == keys.len()
            });
            if out.len() == keys.len() {
                break;
            }
        }
        out
    }

    /// The first page that names `name` as a source: not a table of
    /// contents, the whole phrase, and a name of two content words or
    /// more, else a page about care, maintenance or parts.
    fn page_naming(&self, name: &str) -> Option<(i64, i64)> {
        let n = fold(name);
        if n.chars().count() < 4 {
            return None;
        }
        let specific = content_words(&n) >= 2;
        let phrase = format!(" {n} ");
        self.pages
            .iter()
            .find(|p| !p.toc && (specific || p.cue) && p.folded.contains(&phrase))
            .map(|p| (p.document_id, p.page_no))
    }

    /// The first page (not a table of contents) with the part number `pn`
    /// (compact) in whole words.
    fn page_with_part_number(&self, pn: &str) -> Option<(i64, i64)> {
        self.pages
            .iter()
            .find(|p| !p.toc && has_part_number(&p.alnum, pn))
            .map(|p| (p.document_id, p.page_no))
    }
}

fn code_lines(
    conn: &Connection,
    device_id: i64,
    docs: &[i64],
    index: &PageIndex,
    hidden_docs: &HashSet<i64>,
) -> Result<Vec<Raw>, DbError> {
    let mut cards: Vec<_> = code_cards::for_device(conn, device_id)?
        .into_iter()
        .filter(|c| c.status != CardStatus::Hidden)
        // A card whose own document is left out for this reader (a LAN
        // guest's hidden documents) is left out, as on `/codes`: it does
        // not move to another page.
        .filter(|c| !c.document_id.is_some_and(|d| hidden_docs.contains(&d)))
        .collect();
    // Confirmed first (one line per code), then in code order.
    cards.sort_by_key(|c| (c.status.rank(), code_cards::key_order(&c.code_key)));
    let own = |c: &code_cards::Card| match (c.document_id, c.page_no) {
        (Some(d), Some(p))
            if docs.contains(&d)
                && index.page(d, p).is_some_and(|x| !x.toc)
                && index.has_code(d, p, &c.code_key) =>
        {
            Some((d, p))
        }
        _ => None,
    };
    // The codes that need a page found by their words: looked up in one
    // pass over the pages.
    let wanted: HashSet<String> = cards
        .iter()
        .filter(|c| own(c).is_none() && index.found_page(&c.code_key).is_none())
        .map(|c| c.code_key.clone())
        .collect();
    let in_words = index.first_pages_with_codes(&wanted);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in cards {
        if seen.contains(&c.code_key) {
            continue;
        }
        let page = own(&c)
            .or_else(|| index.found_page(&c.code_key))
            .or_else(|| in_words.get(&c.code_key).copied());
        // A code on no page of the device's manuals is left out.
        let Some((document_id, page_no)) = page else {
            continue;
        };
        seen.insert(c.code_key.clone());
        let mut text = c.meaning.trim().to_owned();
        if !c.remedy.trim().is_empty() {
            if !text.is_empty() {
                text.push_str(" — ");
            }
            text.push_str(c.remedy.trim());
        }
        out.push(Raw {
            section: "codes",
            key: format!("code:{}", c.code_key),
            label: c.code.clone(),
            text,
            document_id,
            page_no,
            source: Source::Card,
            unconfirmed: c.status == CardStatus::Suggested,
        });
    }
    out.sort_by(|a, b| {
        code_cards::key_order(&normalize_code(&a.label))
            .cmp(&code_cards::key_order(&normalize_code(&b.label)))
    });
    Ok(out)
}

fn task_lines(
    conn: &Connection,
    device_id: i64,
    docs: &[i64],
    index: &PageIndex,
) -> Result<Vec<Raw>, DbError> {
    let mut out = Vec::new();
    for t in maintenance::for_device(conn, device_id)? {
        let own = match (t.document_id, t.page_no) {
            (Some(d), Some(p)) if docs.contains(&d) && index.exists(d, p) => Some((d, p)),
            _ => None,
        };
        // Else the first page that names the task; none: no line.
        let Some((document_id, page_no)) = own.or_else(|| index.page_naming(&t.title)) else {
            continue;
        };
        let unit = t.unit.as_str();
        let text = if t.every == 1 {
            format!("every {unit}")
        } else {
            format!("every {} {unit}s", t.every)
        };
        out.push(Raw {
            section: "maintenance",
            key: format!("task:{}", t.id),
            label: t.title.clone(),
            text,
            document_id,
            page_no,
            source: Source::Task,
            unconfirmed: false,
        });
    }
    out.sort_by_key(|r| r.label.to_lowercase());
    Ok(out)
}

fn part_lines(conn: &Connection, device_id: i64, index: &PageIndex) -> Result<Vec<Raw>, DbError> {
    let mut out = Vec::new();
    for c in consumables::for_device(conn, device_id)? {
        let pn = c
            .part_number
            .as_deref()
            .map(compact)
            .filter(|p| p.chars().count() >= 4);
        let page = pn
            .as_deref()
            .and_then(|pn| index.page_with_part_number(pn))
            .or_else(|| index.page_naming(&c.name));
        let Some((document_id, page_no)) = page else {
            continue;
        };
        let mut text = c
            .part_number
            .as_deref()
            .filter(|p| !normalize_model(p).is_empty())
            .map(|p| format!("Part no. {p}"))
            .unwrap_or_default();
        if c.quantity > 1 {
            if !text.is_empty() {
                text.push_str(", ");
            }
            text.push_str(&format!("keep {}", c.quantity));
        }
        out.push(Raw {
            section: "consumables",
            key: format!("part:{}", c.id),
            label: c.name.clone(),
            text,
            document_id,
            page_no,
            source: Source::Part,
            unconfirmed: false,
        });
    }
    out.sort_by_key(|r| r.label.to_lowercase());
    Ok(out)
}

/// The key of a figure legend line: the figure and the entry's symbol
/// (folded; its own characters when it has no letters or digits), so an
/// edit stays with its symbol when other entries come or go.
fn legend_key(figure_id: i64, symbol: &str) -> String {
    let mut s = fold(symbol);
    if s.is_empty() {
        s = symbol.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let s: String = s.chars().take(200).collect();
    format!("fig:{figure_id}:{s}")
}

/// The key of a legend line whose folded symbol another entry of the
/// same figure has already: the symbol's own characters
/// (`fig:<figure>:raw:<symbol>`).
fn legend_raw_key(figure_id: i64, symbol: &str) -> String {
    let s: String = symbol
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    format!("fig:{figure_id}:raw:{s}")
}

fn function_lines(
    conn: &Connection,
    device_id: i64,
    docs: &[i64],
    index: &PageIndex,
    audience: Audience,
) -> Result<Vec<Raw>, DbError> {
    let mut out = Vec::new();
    // Guests get no AI-derived line at all: not even approved text. With
    // AI or the feature off, the sheet holds confirmed data only.
    if audience == Audience::Guest || !crate::ai::cheat::shown(conn)? {
        return Ok(out);
    }
    let mut legend = 0;
    for &doc in docs {
        for f in ai_figures::figures(conn, doc)? {
            let reviewed = f.model.is_some()
                && matches!(
                    f.status,
                    manualhive_db::ai_text::TextStatus::Approved
                        | manualhive_db::ai_text::TextStatus::Edited
                );
            if !reviewed {
                continue;
            }
            let mut keys = HashSet::new();
            for e in &f.legend {
                if legend >= MAX_LEGEND_LINES || e.symbol.trim().is_empty() {
                    continue;
                }
                // One line per entry of a figure: keyed by the folded
                // symbol; when folding makes two symbols one ("A"/"a",
                // "①"/"1", "°C"/"C") the later one is keyed by its own
                // characters, and the very same symbol again by its
                // position (never dropped).
                let mut key = legend_key(f.id, &e.symbol);
                if keys.contains(&key) {
                    key = legend_raw_key(f.id, &e.symbol);
                    let base = key.clone();
                    let mut n = 2;
                    while keys.contains(&key) {
                        key = format!("{base}#{n}");
                        n += 1;
                    }
                }
                keys.insert(key.clone());
                legend += 1;
                out.push(Raw {
                    section: "functions",
                    key,
                    label: e.symbol.clone(),
                    text: e.meaning.clone(),
                    document_id: doc,
                    page_no: f.page_no,
                    source: Source::Figure,
                    unconfirmed: false,
                });
            }
        }
    }
    let mut names = HashSet::new();
    for f in cheat_sheets::functions(conn, device_id)? {
        if !docs.contains(&f.document_id) {
            continue;
        }
        // The quote must still stand on its page (the page may have been
        // read again since).
        let Some(page) = index.page(f.document_id, f.page_no) else {
            continue;
        };
        if find_quote(&page.text, &f.quote).is_none() {
            continue;
        }
        let key = format!("fn:{}", fold(&f.name));
        if !names.insert(key.clone()) {
            continue;
        }
        out.push(Raw {
            section: "functions",
            key,
            label: f.name.clone(),
            text: f.description.clone(),
            document_id: f.document_id,
            page_no: f.page_no,
            source: Source::Ai,
            unconfirmed: false,
        });
    }
    Ok(out)
}

/// Applies the edits to a raw line: the line as `audience` sees it, or
/// `None` when it is not on their sheet.
fn finish(
    raw: Raw,
    edit: Option<&Edit>,
    titles: &HashMap<i64, String>,
    audience: Audience,
) -> Option<Line> {
    let generated = cap(&raw.text, MAX_TEXT_CHARS);
    let ai = matches!(raw.source, Source::Figure | Source::Ai);
    let user_text = edit.and_then(|e| e.user_text.clone());
    let hidden = edit.is_some_and(|e| e.hidden);
    let base_matches = edit.is_some_and(|e| e.base_text == generated);
    let approved = edit.is_some_and(|e| e.approved) && base_matches;
    let stale = edit.is_some_and(|e| e.user_text.is_some() || e.approved) && !base_matches;
    // AI text needs an editor unless it is reader-visible already
    // (approved or edited figures) or the editor approved it here or wrote
    // their own words.
    let needs_approval = raw.source == Source::Ai && user_text.is_none() && !approved;
    let reader_visible = !hidden && !needs_approval;
    let visible = match audience {
        Audience::Editor => true,
        Audience::Reader => reader_visible,
        Audience::Guest => reader_visible && !ai,
    };
    if !visible {
        return None;
    }
    let text = user_text.clone().unwrap_or_else(|| generated.clone());
    let review = (audience == Audience::Editor).then(|| Review {
        generated: generated.clone(),
        reader_visible,
        hidden,
        edited: user_text.is_some(),
        approved,
        needs_approval,
        stale,
        unconfirmed: raw.unconfirmed,
    });
    Some(Line {
        key: raw.key,
        label: cap(&raw.label, MAX_LABEL_CHARS),
        text: cap(&text, MAX_TEXT_CHARS),
        document_title: titles.get(&raw.document_id).cloned().unwrap_or_default(),
        document_id: raw.document_id,
        page_no: raw.page_no,
        source: raw.source,
        ai,
        review,
    })
}

/// The raw lines of every section and the manuals' titles.
fn raw_lines(
    conn: &Connection,
    device_id: i64,
    audience: Audience,
    hidden_docs: &HashSet<i64>,
) -> Result<(Vec<Raw>, HashMap<i64, String>), DbError> {
    let manuals = manuals(conn, device_id, hidden_docs)?;
    let docs: Vec<i64> = manuals.iter().map(|(id, _)| *id).collect();
    let index = PageIndex::load(conn, &docs)?;
    let mut raw = function_lines(conn, device_id, &docs, &index, audience)?;
    raw.extend(code_lines(conn, device_id, &docs, &index, hidden_docs)?);
    raw.extend(task_lines(conn, device_id, &docs, &index)?);
    raw.extend(part_lines(conn, device_id, &index)?);
    // Every line needs a source page that exists.
    raw.retain(|r| docs.contains(&r.document_id) && index.exists(r.document_id, r.page_no));
    Ok((raw, manuals.into_iter().collect()))
}

/// The generated (unedited) text of a line of a device's sheet, as an
/// editor sees it; `None` when there is no such line.
pub fn generated_text(
    conn: &Connection,
    device_id: i64,
    key: &str,
) -> Result<Option<Generated>, DbError> {
    let (raw, _) = raw_lines(conn, device_id, Audience::Editor, &HashSet::new())?;
    Ok(raw.into_iter().find(|r| r.key == key).map(|r| Generated {
        text: cap(&r.text, MAX_TEXT_CHARS),
        source: r.source,
        ai_document: matches!(r.source, Source::Figure | Source::Ai).then_some(r.document_id),
    }))
}

/// A line's generated text ([`generated_text`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    pub text: String,
    pub source: Source,
    /// The document an AI-derived line (figure legend, key function) comes
    /// from: stored with an edit of it, so its AI text is cleared when the
    /// document may no longer be read by AI (migration 0030).
    pub ai_document: Option<i64>,
}

/// What [`backfill_edit_sources`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Backfilled {
    /// Edits given their source document.
    pub sourced: usize,
    /// Edits whose source is gone or no longer AI-readable: AI text cleared.
    pub cleared: usize,
}

/// Gives the edits stored before migration 0030 their source document:
/// a figure legend line's figure, a key function line's function (its
/// name folded as on the sheet). An edit whose source is gone, or may no
/// longer be read by AI, loses its AI text and approval
/// ([`cheat_sheets::clear_ai_text`]: an edit left with nothing goes). Runs at server start;
/// does nothing once every such edit has a source or no AI text.
pub fn backfill_edit_sources(conn: &Connection) -> Result<Backfilled, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, device_id, line_key FROM cheat_sheet_edits
         WHERE source_document_id IS NULL AND (base_text <> '' OR approved = 1)
           AND (line_key LIKE 'fig:%' OR line_key LIKE 'fn:%')",
    )?;
    let rows: Vec<(i64, i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut done = Backfilled::default();
    for (id, device_id, key) in rows {
        let doc: Option<i64> = if let Some(rest) = key.strip_prefix("fig:") {
            match rest.split(':').next().and_then(|n| n.parse::<i64>().ok()) {
                Some(figure) => {
                    use manualhive_db::rusqlite::OptionalExtension;
                    conn.query_row(
                        "SELECT document_id FROM ai_figures WHERE id = ?1",
                        [figure],
                        |r| r.get(0),
                    )
                    .optional()?
                }
                None => None,
            }
        } else {
            let name = key.strip_prefix("fn:").unwrap_or_default();
            cheat_sheets::functions(conn, device_id)?
                .into_iter()
                .find(|f| fold(&f.name) == name)
                .map(|f| f.document_id)
        };
        match doc {
            Some(d) if manualhive_db::ai_text::readable(conn, d)? => {
                conn.execute(
                    "UPDATE cheat_sheet_edits SET source_document_id = ?2 WHERE id = ?1",
                    (id, d),
                )?;
                done.sourced += 1;
            }
            _ => {
                cheat_sheets::clear_ai_text(conn, id)?;
                done.cleared += 1;
            }
        }
    }
    Ok(done)
}

/// A device's cheat sheet for `audience`; `hidden_docs` are left out
/// (the LAN guest's hidden documents).
pub fn build(
    conn: &Connection,
    device_id: i64,
    audience: Audience,
    hidden_docs: &HashSet<i64>,
) -> Result<Sheet, DbError> {
    let device = devices::get(conn, device_id)?;
    let brand = match device.brand_id {
        Some(b) => Some(manualhive_db::brands::get(conn, b)?.name),
        None => None,
    };
    let subtitle = [brand.as_deref(), device.model.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let (raw, titles) = raw_lines(conn, device_id, audience, hidden_docs)?;
    let edits = cheat_sheets::edits(conn, device_id)?;
    let orphans = if audience == Audience::Editor {
        let present: HashSet<&str> = raw.iter().map(|r| r.key.as_str()).collect();
        // With AI or the feature off, AI-derived lines are left off on
        // purpose: their edits wait, they are not orphaned.
        let ai_on = crate::ai::cheat::shown(conn)?;
        let mut out: Vec<Orphan> = edits
            .values()
            .filter(|e| !present.contains(e.line_key.as_str()))
            .filter(|e| ai_on || !ai_derived_key(&e.line_key))
            .map(|e| {
                let (kind, name) = key_kind(&e.line_key);
                Orphan {
                    key: e.line_key.clone(),
                    kind,
                    name,
                    text: e.user_text.clone(),
                    hidden: e.hidden,
                    approved: e.approved,
                    base_text: e.base_text.clone(),
                    edited_at: e.edited_at,
                }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    } else {
        Vec::new()
    };
    let mut sections: Vec<Section> = SECTIONS
        .iter()
        .map(|id| Section {
            id,
            lines: Vec::new(),
            more: 0,
        })
        .collect();
    for r in raw {
        let Some(section) = sections.iter_mut().find(|s| s.id == r.section) else {
            continue;
        };
        let edit = edits.get(&r.key);
        if let Some(line) = finish(r, edit, &titles, audience) {
            if section.lines.len() < MAX_LINES {
                section.lines.push(line);
            } else {
                section.more += 1;
            }
        }
    }
    Ok(Sheet {
        device_id,
        name: device.name,
        subtitle,
        sections,
        orphans,
    })
}

/// The printed heading of a section.
pub fn section_title(id: &str) -> &'static str {
    match id {
        "functions" => "Key functions",
        "codes" => "Error codes",
        "maintenance" => "Maintenance",
        _ => "Consumables",
    }
}

/// The printed page of a sheet (whose lines are already the audience's:
/// build it for [`Audience::Reader`] or [`Audience::Guest`]). `url` goes
/// into the QR code (the device in the app).
pub fn print_sheet(
    sheet: &Sheet,
    url: Option<String>,
    footer: String,
    paper: manualhive_ingest::cheatsheet::Paper,
) -> manualhive_ingest::cheatsheet::PrintSheet {
    use manualhive_ingest::cheatsheet::{PrintLine, PrintSection, PrintSheet};
    PrintSheet {
        name: sheet.name.clone(),
        subtitle: sheet.subtitle.clone(),
        url,
        footer,
        paper,
        sections: sheet
            .sections
            .iter()
            .map(|s| PrintSection {
                title: section_title(s.id).into(),
                lines: s
                    .lines
                    .iter()
                    .map(|l| PrintLine {
                        label: l.label.clone(),
                        text: l.text.clone(),
                        page_no: l.page_no,
                    })
                    .collect(),
                more: s.more,
            })
            .collect(),
    }
}

/// Leaves out the lines that mention an amount (a redacted binder, a LAN
/// guest).
pub fn without_amounts(sheet: &mut Sheet) {
    for s in &mut sheet.sections {
        s.lines.retain(|l| {
            !crate::lan::mentions_amount(&l.label) && !crate::lan::mentions_amount(&l.text)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_found_in_words() {
        assert!(text_has_code("Code E 24: pump blocked", "E24"));
        assert!(text_has_code("F-03 heater", &normalize_code("F-03")));
        assert!(!text_has_code("E240 something", "E24"));
        assert_eq!(compact("Part no. 00 611 857"), "PARTNO00611857");
        let toks = alnum_tokens("Filter set  Part no. 00 611 857, also 4711-0");
        assert!(has_part_number(&toks, "00611857"));
        assert!(has_part_number(&toks, "47110"));
        assert!(!has_part_number(&toks, "0061185"), "a word cut in two");
        assert!(!has_part_number(&alnum_tokens("No. 100611857"), "00611857"));
        assert!(!has_part_number(&alnum_tokens("00611857X"), "00611857"));
    }

    #[test]
    fn tables_of_contents_are_recognised() {
        let toc = "Contents\nSafety ........ 2\nFilter ........ 14\nError codes ........ 20\n";
        assert!(looks_like_toc(toc, 40));
        let numbered = "Inhalt\nSicherheit 2\nFilter 14\nFehlercodes 20\nPflege 22\n";
        assert!(looks_like_toc(numbered, 40));
        let index = (1..=8)
            .map(|i| format!("Topic {i} {}", i * 3))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(looks_like_toc(&index, 40));
        for page in [
            "Care and maintenance\nClean the filter every month.\nDescale every 3 months.",
            "Error codes\nE01 No water supply Open the tap.\nE02 Drain pump blocked",
            "Filter set  Part no. 00 611 857",
            "Height 85\nWidth 60\nDepth 55\nWeight 70\nCapacity 7\nNoise 49",
            // Display messages with leaders that lead to words.
            "Display messages\nLo ........ low water\nHi ........ too hot\n\
             dE ........ door open\nCL … child lock on",
            // Programme durations rise past the manual's page count.
            "Programmes\nQuick 30\nDaily 60\nEco 180\nIntensive 210\nHygiene 240\nNight 300",
        ] {
            assert!(!looks_like_toc(page, 24), "{page}");
        }
        // The same numbers are page numbers in a big enough manual.
        assert!(looks_like_toc(
            "Contents\nQuick 30\nDaily 60\nEco 180\nIntensive 210\nHygiene 240",
            400
        ));
        assert_eq!(toc_page_number("Safety ........ 12", 20), Some(12));
        assert_eq!(toc_page_number("Safety ........12.", 20), Some(12));
        assert_eq!(toc_page_number("Lo ........ low", 20), None);
        assert_eq!(toc_page_number("Eco 180", 20), None);
        assert_eq!(content_words(&fold("Filter")), 1);
        assert_eq!(content_words(&fold("Clean the filter")), 2);
        assert_eq!(legend_key(7, "Snow-flake"), "fig:7:snow flake");
        assert_eq!(legend_key(7, " ❄ "), "fig:7:❄");
        assert_eq!(legend_raw_key(7, " °C "), "fig:7:raw:°C");
    }
}
