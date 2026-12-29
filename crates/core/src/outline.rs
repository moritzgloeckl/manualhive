//! PDF outline (bookmark) cleanup and the chapter list shown on a device.
//!
//! Manufacturer PDFs often carry outlines that are hard to read as is:
//! symbol-font glyphs in front of titles ("8 Bestimmungsgemäßer Gebrauch",
//! "( Sicherheitshinweise"), table-of-contents entries with their printed
//! page number ("Umweltschutz 11"), hyphenation splits ("Programm-
//! einstellungen"), and callouts repeated on every page (": Warnung",
//! "Lebensgefahr!"). [`clean_titles`] tidies the titles of every entry;
//! [`chapters`] picks the entries worth showing as chapter shortcuts.

use std::collections::{HashMap, HashSet};

/// One outline entry, flat and in document order (`level` 0 = top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub level: usize,
    pub title: String,
    pub page_no: Option<i64>,
}

/// A chapter shortcut: index into the input, cleaned title, page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub index: usize,
    pub title: String,
    pub page_no: i64,
}

/// Words after "Xyz-" that mean the hyphen is a real one ("Gebrauchs- und
/// Aufstellanleitung"), not a line-break split.
const CONJUNCTIONS: &[&str] = &[
    "und", "oder", "bzw", "bzw.", "sowie", "als", "and", "or", "et", "ou", "&", "/",
];

fn collapse(s: &str) -> String {
    crate::clean_text(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Joins "Programm- einstellungen" → "Programmeinstellungen" (a letter,
/// a hyphen, a space and a lowercase word that is not a conjunction).
fn join_hyphenation(s: &str) -> String {
    let words: Vec<&str> = s.split(' ').collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if i > 0 {
            let prev_joined = out.ends_with('\u{0}');
            if prev_joined {
                out.pop();
            } else {
                out.push(' ');
            }
        }
        out.push_str(w);
        let next = words.get(i + 1);
        let before_hyphen = w.strip_suffix('-');
        if let (Some(stem), Some(next)) = (before_hyphen, next)
            && stem.chars().last().is_some_and(char::is_alphabetic)
            && next.chars().next().is_some_and(char::is_lowercase)
            && !CONJUNCTIONS.contains(&next.trim_end_matches([',', '.']))
        {
            out.pop(); // the hyphen
            out.push('\u{0}'); // marker: no space before the next word
        }
        i += 1;
    }
    out.replace('\u{0}', "")
}

/// Splits a leading "X " where X is one character and the rest starts with
/// an uppercase letter or digit-free text ("8 Bestimmungsgemäßer", "( Sich…",
/// "Z Wäsche"). Returns (glyph, rest).
fn glyph_prefix(s: &str) -> Option<(char, &str)> {
    let mut it = s.char_indices();
    let (_, c) = it.next()?;
    let (sp, space) = it.next()?;
    if space != ' ' {
        return None;
    }
    let rest = &s[sp + 1..];
    let first = rest.chars().next()?;
    if c.is_alphanumeric() {
        // A letter or digit counts only before a capitalised word.
        first.is_uppercase().then_some((c, rest))
    } else if c.is_whitespace() || c == ':' {
        None
    } else {
        Some((c, rest))
    }
}

/// A trailing " 12" that is a printed page reference: a number not before
/// the entry's own page, after text with letters.
fn strip_page_ref(s: &str, page_no: Option<i64>) -> Option<(&str, i64)> {
    let (head, num) = s.rsplit_once(' ')?;
    if num.is_empty() || num.len() > 4 || !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: i64 = num.parse().ok()?;
    if page_no.is_some_and(|p| n < p) {
        return None;
    }
    let head = head.trim_end_matches([' ', '.', '…']);
    (letter_run(head) >= 3).then_some((head, n))
}

/// Longest run of consecutive letters.
fn letter_run(s: &str) -> usize {
    let mut best = 0;
    let mut run = 0;
    for c in s.chars() {
        if c.is_alphabetic() {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// Parent index of every entry (from the levels).
fn parents(entries: &[OutlineEntry]) -> Vec<Option<usize>> {
    let mut stack: Vec<usize> = Vec::new();
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            while stack.last().is_some_and(|&p| entries[p].level >= e.level) {
                stack.pop();
            }
            let parent = stack.last().copied();
            stack.push(i);
            parent
        })
        .collect()
}

/// Cleaned titles and whether each had a printed page reference.
struct Cleaned {
    titles: Vec<String>,
    /// The printed page number of a table-of-contents entry.
    page_ref: Vec<Option<i64>>,
}

fn clean(entries: &[OutlineEntry]) -> Cleaned {
    let parent = parents(entries);
    let mut titles: Vec<String> = entries
        .iter()
        .map(|e| join_hyphenation(&collapse(&e.title)))
        .collect();
    // Glyph prefixes, decided per group of siblings: strip non-alphanumeric
    // glyphs always; letters and digits only when most siblings have one
    // and they are not a real numbering (all digits, ascending).
    let mut groups: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (i, p) in parent.iter().enumerate() {
        groups.entry(*p).or_default().push(i);
    }
    for members in groups.values() {
        let prefixed: Vec<(usize, char)> = members
            .iter()
            .filter_map(|&i| glyph_prefix(&titles[i]).map(|(c, _)| (i, c)))
            .collect();
        let alnum: Vec<char> = prefixed
            .iter()
            .map(|&(_, c)| c)
            .filter(|c| c.is_alphanumeric())
            .collect();
        let numbering = !alnum.is_empty()
            && alnum.iter().all(char::is_ascii_digit)
            && alnum.windows(2).all(|w| w[0] <= w[1]);
        let most = prefixed.len() * 2 > members.len();
        for &(i, c) in &prefixed {
            if !c.is_alphanumeric() || (most && !numbering) {
                let rest = glyph_prefix(&titles[i]).map(|(_, r)| r.to_owned());
                if let Some(rest) = rest {
                    titles[i] = rest;
                }
            }
        }
    }
    // Trailing page references, only where the outline clearly copies the
    // printed contents: 4+ siblings ending in a number, ascending. A lone
    // "Schritt 1" or "Programm 90" keeps its number.
    let mut page_ref = vec![None; entries.len()];
    let mut members: Vec<&Vec<usize>> = groups.values().collect();
    members.sort();
    for group in members {
        let refs: Vec<(usize, String, i64)> = group
            .iter()
            .filter_map(|&i| {
                strip_page_ref(&titles[i], entries[i].page_no).map(|(h, n)| (i, h.to_owned(), n))
            })
            .collect();
        // Ascending, give or take a stray entry: 3 of 4 neighbours in order.
        let pairs = refs.len().saturating_sub(1);
        let in_order = refs.windows(2).filter(|w| w[0].2 <= w[1].2).count();
        let rising = refs.windows(2).any(|w| w[0].2 < w[1].2);
        let ascending = rising && in_order * 4 >= pairs * 3;
        if refs.len() >= 4 && ascending {
            for (i, head, n) in refs {
                titles[i] = head;
                page_ref[i] = Some(n);
            }
        }
    }
    Cleaned { titles, page_ref }
}

/// The titles of `entries`, cleaned (glyph prefixes, page references and
/// hyphenation splits removed, whitespace collapsed). One per entry; no
/// entry is dropped.
pub fn clean_titles(entries: &[OutlineEntry]) -> Vec<String> {
    clean(entries).titles
}

/// Most chapters returned (the web shows a few and "All sections (n)").
const MAX_CHAPTERS: usize = 60;

/// The chapter shortcuts of an outline: cleaned, without callouts and
/// front matter (foreword, contents, index, pages 1–2), each title once, in page order. When the outline copies
/// the printed table of contents (4+ entries ending in a page number),
/// those entries are the chapters, at the page of the matching chapter
/// entry (else the printed number, shifted like the matched ones). Else
/// the shallowest level with at least 4 distinct entries over at least 3
/// pages.
pub fn chapters(entries: &[OutlineEntry]) -> Vec<Chapter> {
    let Cleaned { titles, page_ref } = clean(entries);
    let n = entries.len();
    let is_leaf: Vec<bool> = (0..n)
        .map(|i| {
            entries
                .get(i + 1)
                .is_none_or(|nx| nx.level <= entries[i].level)
        })
        .collect();
    let key = |t: &str| t.to_lowercase();
    // Callouts: leaf titles repeated 3+ times.
    let mut leaf_count: HashMap<String, usize> = HashMap::new();
    for i in 0..n {
        if is_leaf[i] {
            *leaf_count.entry(key(&titles[i])).or_default() += 1;
        }
    }
    let real_chapters = entries.iter().any(|e| e.page_no.is_some_and(|p| p >= 3));
    // Titles that also exist as an entry without a page reference: the
    // table-of-contents copy (pointing at the contents page) goes.
    let without_ref: HashSet<String> = (0..n)
        .filter(|&i| page_ref[i].is_none())
        .map(|i| key(&titles[i]))
        .collect();
    let keep: Vec<bool> = (0..n)
        .map(|i| {
            let e = &entries[i];
            let t = &titles[i];
            let raw = e.title.trim_start();
            e.page_no.is_some()
                && !raw.starts_with(':')
                && !t.starts_with(':')
                && letter_run(t) >= 3
                && !crate::titles::is_front_matter(t)
                && !(is_leaf[i] && leaf_count.get(&key(t)).copied().unwrap_or(0) >= 3)
                && !(real_chapters && is_leaf[i] && e.page_no.is_some_and(|p| p <= 2))
        })
        .collect();
    // The printed table of contents, when the outline has one.
    let contents: Vec<usize> = (0..n)
        .filter(|&i| keep[i] && page_ref[i].is_some())
        .collect();
    if contents.len() >= 4 {
        let first_real = |i: usize| {
            (0..n).find(|&j| {
                j != i
                    && page_ref[j].is_none()
                    && entries[j].page_no.is_some()
                    && key(&titles[j]) == key(&titles[i])
            })
        };
        let matched: Vec<(usize, Option<usize>)> =
            contents.iter().map(|&i| (i, first_real(i))).collect();
        let mut shifts: Vec<i64> = matched
            .iter()
            .filter_map(|&(i, j)| Some(entries[j?].page_no? - page_ref[i]?))
            .collect();
        shifts.sort_unstable();
        let shift = shifts.get(shifts.len() / 2).copied().unwrap_or(0);
        let mut seen = HashSet::new();
        let mut c: Vec<Chapter> = matched
            .into_iter()
            .filter(|&(i, _)| seen.insert(key(&titles[i])))
            .map(|(i, j)| match j {
                Some(j) => Chapter {
                    index: j,
                    title: titles[i].clone(),
                    page_no: entries[j].page_no.unwrap_or(1),
                },
                None => Chapter {
                    index: i,
                    title: titles[i].clone(),
                    page_no: (page_ref[i].unwrap_or(1) + shift).max(1),
                },
            })
            .collect();
        c.sort_by_key(|c| (c.page_no, c.index));
        c.truncate(MAX_CHAPTERS);
        return c;
    }
    let keep: Vec<bool> = (0..n)
        .map(|i| keep[i] && !(page_ref[i].is_some() && without_ref.contains(&key(&titles[i]))))
        .collect();
    let mut levels: Vec<usize> = (0..n)
        .filter(|&i| keep[i])
        .map(|i| entries[i].level)
        .collect();
    levels.sort_unstable();
    levels.dedup();
    let pick = |level: usize| -> Vec<Chapter> {
        let mut seen = HashSet::new();
        let mut c: Vec<Chapter> = (0..n)
            .filter(|&i| keep[i] && entries[i].level == level)
            .filter(|&i| seen.insert(key(&titles[i])))
            .map(|i| Chapter {
                index: i,
                title: titles[i].clone(),
                page_no: entries[i].page_no.unwrap_or(1),
            })
            .collect();
        // Reading order (contents entries can come before the chapters).
        c.sort_by_key(|c| (c.page_no, c.index));
        c
    };
    let good = |c: &[Chapter]| {
        c.len() >= 4 && c.iter().map(|c| c.page_no).collect::<HashSet<_>>().len() >= 3
    };
    let mut fallback: Vec<Chapter> = Vec::new();
    for &level in &levels {
        let c = pick(level);
        if good(&c) {
            return c.into_iter().take(MAX_CHAPTERS).collect();
        }
        if fallback.is_empty() {
            fallback = c;
        }
    }
    fallback.into_iter().take(MAX_CHAPTERS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(level: usize, title: &str, page: i64) -> OutlineEntry {
        OutlineEntry {
            level,
            title: title.into(),
            page_no: Some(page),
        }
    }

    /// The start of a real Siemens washing machine manual's outline.
    fn bsh() -> Vec<OutlineEntry> {
        let mut v = vec![
            e(0, "Waschmaschine", 1),
            e(1, "WM..N...", 1),
            e(0, "Ihre neue Waschmaschine", 2),
            e(0, "Darstellungsregeln", 2),
            e(0, ": Warnung!", 2),
            e(0, "Achtung!", 2),
            e(0, "Hinweis / Tipp", 2),
            e(0, "1. 2. 3. / a) b) c)", 2),
            e(
                0,
                "Inhaltsverzeichnisde Gebrauchs- und Aufstellanleitung",
                3,
            ),
        ];
        for (t, p) in [
            ("8 Bestimmungsgemäßer Gebrauch 4", 3),
            ("( Sicherheitshinweise 5", 3),
            ("7 Umweltschutz 11", 3),
            ("5 Positionieren und Anschließen 12", 3),
            ("* Das Gerät kennen lernen 20", 3),
            ("Z Wäsche 24", 3),
            ("C Waschmittel 25", 3),
            ("0 Programmvoreinstellungen 26", 3),
            ("\\ Zusätzliche Programm- einstellungen 28", 3),
            ("1 Gerät bedienen 29", 3),
            ("H Sensoren 34", 3),
            ("Q Geräteeinstellungen 34", 3),
            ("2 Reinigen und Warten 35", 4),
            ("3 Störungen und Abhilfemaßnahmen 40", 4),
            ("4 Kundendienst 44", 4),
            ("J Technische Daten 44", 4),
            ("r Aqua-Stop-Garantie 45", 4),
        ] {
            v.push(e(1, t, p));
        }
        v.push(e(1, "8 Bestimmungsgemäßer Gebrauch", 4));
        v.push(e(2, "Bestimmungsgemäßer Gebrauch", 4));
        v.push(e(1, "( Sicherheitshinweise", 5));
        v.push(e(2, "Sicherheitshinweise", 5));
        v.push(e(2, "Kinder/Personen/Haustiere", 5));
        for (t, p) in [
            (": Warnung", 5),
            ("Lebensgefahr!", 5),
            (": Warnung", 5),
            ("Lebensgefahr!", 5),
            (": Warnung", 6),
            ("Vergiftungssgefahr!", 6),
        ] {
            v.push(e(3, t, p));
        }
        v.push(e(2, "Reinigung/Wartung", 10));
        v.push(e(3, ": Warnung", 10));
        v.push(e(3, "Lebensgefahr!", 10));
        v.push(e(1, "7 Umweltschutz", 11));
        v.push(e(2, "Umweltschutz", 11));
        v.push(e(1, "5 Positionieren und Anschließen", 12));
        v.push(e(1, "* Das Gerät kennen lernen", 20));
        v.push(e(1, "\\ Zusätzliche Programm- einstellungen", 28));
        v.push(e(1, "3 Störungen und Abhilfemaßnahmen", 40));
        v.push(e(1, "J Technische Daten", 44));
        v
    }

    #[test]
    fn titles_lose_glyphs_page_refs_and_splits() {
        let t = clean_titles(&bsh());
        assert_eq!(t[9], "Bestimmungsgemäßer Gebrauch");
        assert_eq!(t[10], "Sicherheitshinweise");
        assert_eq!(t[14], "Wäsche");
        assert_eq!(t[17], "Zusätzliche Programmeinstellungen");
        assert_eq!(t[24], "Technische Daten");
        assert_eq!(t[25], "Aqua-Stop-Garantie");
        // Real hyphens and the contents heading stay as they are.
        assert_eq!(
            t[8],
            "Inhaltsverzeichnisde Gebrauchs- und Aufstellanleitung"
        );
    }

    #[test]
    fn trailing_numbers_stay_unless_the_outline_copies_the_contents() {
        let v = vec![
            e(0, "Erste Schritte", 3),
            e(1, "Schritt 1", 3),
            e(1, "Schritt 2", 4),
            e(0, "Programme", 10),
            e(1, "Programm 90", 10),
            e(1, "Eco 40-60", 11),
            e(0, "Reinigung", 20),
        ];
        let t = clean_titles(&v);
        assert_eq!(t[1], "Schritt 1");
        assert_eq!(t[2], "Schritt 2");
        assert_eq!(t[4], "Programm 90");
        // Four siblings with descending numbers are no contents copy either.
        let v: Vec<OutlineEntry> = [
            ("Stufe 90", 2),
            ("Stufe 60", 3),
            ("Stufe 40", 4),
            ("Stufe 30", 5),
        ]
        .iter()
        .map(|&(t, p)| e(0, t, p))
        .collect();
        assert_eq!(
            clean_titles(&v),
            ["Stufe 90", "Stufe 60", "Stufe 40", "Stufe 30"]
        );
    }

    #[test]
    fn chapters_are_the_real_chapters() {
        let c = chapters(&bsh());
        let titles: Vec<&str> = c.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            &titles[..],
            &[
                "Bestimmungsgemäßer Gebrauch",
                "Sicherheitshinweise",
                "Umweltschutz",
                "Positionieren und Anschließen",
                "Das Gerät kennen lernen",
                "Wäsche",
                "Waschmittel",
                "Programmvoreinstellungen",
                "Zusätzliche Programmeinstellungen",
                "Gerät bedienen",
                "Sensoren",
                "Geräteeinstellungen",
                "Reinigen und Warten",
                "Störungen und Abhilfemaßnahmen",
                "Kundendienst",
                "Technische Daten",
                "Aqua-Stop-Garantie",
            ]
        );
        // Real chapter pages, not the contents page, where both exist.
        let page = |t: &str| c.iter().find(|c| c.title == t).unwrap().page_no;
        assert_eq!(page("Sicherheitshinweise"), 5);
        assert_eq!(page("Technische Daten"), 44);
        assert!(
            !titles
                .iter()
                .any(|t| t.contains("Warnung") || t.contains("WM"))
        );
    }

    #[test]
    fn without_contents_the_shallowest_good_level_is_used() {
        let v = vec![
            e(0, "Waschmaschine", 1),
            e(1, "WM..N...", 1),
            e(0, "Achtung!", 2),
            e(0, "Inhalt", 3),
            e(1, "( Sicherheitshinweise", 5),
            e(2, ": Warnung", 5),
            e(2, "Lebensgefahr!", 5),
            e(2, ": Warnung", 6),
            e(2, "Lebensgefahr!", 6),
            e(2, ": Warnung", 7),
            e(2, "Lebensgefahr!", 7),
            e(1, "7 Umweltschutz", 11),
            e(1, "Z Wäsche", 24),
            e(1, "C Waschmittel", 25),
            e(1, "C Waschmittel", 26),
        ];
        let c = chapters(&v);
        let titles: Vec<&str> = c.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Sicherheitshinweise",
                "Umweltschutz",
                "Wäsche",
                "Waschmittel"
            ]
        );
        // Unmatched contents entries use the shifted printed page.
        let mut v = bsh();
        v.retain(|e| !e.title.contains("Technische"));
        v.push(e(1, "Kundendienst", 46));
        v.push(e(1, "J Technische Daten 44", 4));
        let c = chapters(&v);
        let page = |t: &str| c.iter().find(|c| c.title == t).unwrap().page_no;
        assert_eq!(page("Technische Daten"), 44);
    }

    #[test]
    fn a_clean_outline_is_left_alone() {
        // A Yamaha motorcycle manual: clean ALL-CAPS chapters with children.
        let mut v = Vec::new();
        for (t, p) in [
            ("VORWORT", 3),
            ("KENNZEICHNUNG WICHTIGER HINWEISE", 4),
            ("INHALT", 6),
            ("SICHERHEITSINFORMATIONEN", 8),
            ("BESCHREIBUNG", 13),
            ("ARMATUREN, BEDIENUNGSELEMENTE UND DEREN FUNKTION", 16),
            ("ZU IHRER SICHERHEIT – ROUTINEKONTROLLE VOR FAHRTBEGINN", 39),
            ("WICHTIGE FAHR- UND BEDIENUNGSHINWEISE", 42),
            ("REGELMÄSSIGE WARTUNG UND EINSTELLUNG", 46),
            ("TECHNISCHE DATEN", 97),
            ("INDEX", 102),
        ] {
            v.push(e(0, t, p));
            v.push(e(1, "Allgemeines", p));
            v.push(e(1, &format!("{t} 2"), p + 1));
        }
        let titles = clean_titles(&v);
        assert_eq!(titles[0], "VORWORT");
        assert_eq!(titles[21], "WICHTIGE FAHR- UND BEDIENUNGSHINWEISE");
        let c = chapters(&v);
        let t: Vec<&str> = c.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            t,
            [
                "KENNZEICHNUNG WICHTIGER HINWEISE",
                "SICHERHEITSINFORMATIONEN",
                "BESCHREIBUNG",
                "ARMATUREN, BEDIENUNGSELEMENTE UND DEREN FUNKTION",
                "ZU IHRER SICHERHEIT – ROUTINEKONTROLLE VOR FAHRTBEGINN",
                "WICHTIGE FAHR- UND BEDIENUNGSHINWEISE",
                "REGELMÄSSIGE WARTUNG UND EINSTELLUNG",
                "TECHNISCHE DATEN",
            ]
        );
    }

    #[test]
    fn real_numbering_is_kept_and_simple_outlines_work() {
        let v = vec![
            e(0, "1 Safety", 3),
            e(0, "2 Installation", 5),
            e(0, "3 Operation", 9),
            e(0, "4 Cleaning", 14),
        ];
        let c = chapters(&v);
        assert_eq!(c.len(), 4);
        assert_eq!(c[0].title, "1 Safety");
        assert_eq!(c[0].page_no, 3);
        // Few entries: shown anyway.
        let v = vec![e(0, "Intro", 1), e(0, "Use", 3), e(0, "Care", 4)];
        // Front-matter leaves (page 1-2) go when later chapters exist.
        assert_eq!(chapters(&v).len(), 2);
        assert!(chapters(&[]).is_empty());
    }
}
