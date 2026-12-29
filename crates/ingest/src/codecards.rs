//! Error-code table rows → suggested code cards.
//!
//! Manuals explain display codes in a table: one row per code, the code in
//! the first column, then what it means and what to do. [`extract_cards`]
//! finds such rows on a page from its word boxes (or, without boxes, its text
//! lines) and returns `(code, meaning, remedy)` suggestions:
//!
//! 1. Words are grouped into lines (by vertical centre) and lines into cells
//!    (a horizontal gap wider than about 1.5 line heights starts a cell).
//! 2. A line is a *code row* when it starts with a code — the first code
//!    [`manualhive_core::extract_codes`] finds in the line, so its rules
//!    apply (no `M6 x 20`, `230V`, `S. 12`, words without a digit such as
//!    "press E to start") — directly followed by text (at least one word of
//!    three letters; not a comma, which marks prose like "E24, the filter…").
//!    A line whose first word is a short *display code* written like one
//!    (`dE`, `UE`, `4C`, `L`: [`manualhive_core::query_display_code_key`])
//!    in a cell of its own (word boxes needed) is a code row too, but only
//!    in a table that also has ordinary codes (`U`, `L` next to `E2` on a
//!    hob) or, for two characters, on a page that speaks of errors or codes
//!    ([`manualhive_core::has_error_code_keyword`]): a control-panel
//!    legend (`A`, `RQ`, `GO`, `F`) is neither. A two-part code (`F5 E1`) is one
//!    code unless a cell gap separates its parts (a display code and a
//!    service code in columns of their own).
//! 3. Rows only count as a table when at least [`MIN_TABLE_ROWS`] code rows
//!    on the page start at the same horizontal position: a single line that
//!    happens to start with a code is prose.
//!    Two tables side by side (a two-column code table): when a code
//!    starts a cell further right on a line (after a cell gap, followed by
//!    text) at about the same position on at least [`MIN_TABLE_ROWS`] lines,
//!    that position starts a second table column. Lines are split there
//!    (where a cell gap allows it) and each part is read as its own line
//!    of its column; a row's continuation lines come from its own column.
//! 4. Lines after a row (until the next code row) continue it — multi-line
//!    remedies — while they are close below, not larger (a heading), and sit
//!    in the text columns (indented past the code); at most
//!    [`MAX_CONTINUATION_LINES`]. Without word boxes only a directly
//!    following line that goes on in lowercase continues a row.
//! 5. With two or more text columns the first is the meaning and the rest the
//!    remedy (continuation words go to the column they are under). With one
//!    text column the text is split at the first " – " / " - " or sentence
//!    end: "Drain blocked. Clean the filter." → meaning "Drain blocked",
//!    remedy "Clean the filter.".
//!
//! The result is a suggestion: users confirm, edit or hide cards.

use manualhive_core::{extract_codes, has_error_code_keyword, query_display_code_key};
use manualhive_db::code_cards::ExtractedCard;
use manualhive_db::pages::WordBox;

/// Version of these rules: bump it when they change, and the pipeline
/// re-extracts the suggestions of every stored page at startup
/// (`pipeline::refresh_code_rules`).
pub const CARD_RULES_VERSION: u32 = 5;

/// Code rows needed (aligned, on one page) before rows count as a table.
pub const MIN_TABLE_ROWS: usize = 2;
/// Most lines appended to one row.
pub const MAX_CONTINUATION_LINES: usize = 8;
/// Most cards per page.
const MAX_CARDS: usize = 200;
/// Pages with more words than this are not searched for tables (hostile
/// input; a real code table page has far fewer).
const MAX_WORDS: usize = 5000;

/// A word in points (origin top-left).
#[derive(Debug, Clone)]
struct Word {
    text: String,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

impl Word {
    fn h(&self) -> f32 {
        (self.y1 - self.y0).max(0.1)
    }
    fn yc(&self) -> f32 {
        (self.y0 + self.y1) / 2.0
    }
}

#[derive(Debug, Clone)]
struct Line {
    words: Vec<Word>,
    /// Whether the words have real geometry (word boxes).
    geometry: bool,
    /// The table column the line belongs to (0 unless the page has tables
    /// side by side, see [`split_columns`]).
    col: usize,
}

impl Line {
    fn x0(&self) -> f32 {
        self.words.first().map_or(0.0, |w| w.x0)
    }
    fn yc(&self) -> f32 {
        let n = self.words.len().max(1) as f32;
        self.words.iter().map(Word::yc).sum::<f32>() / n
    }
    /// Median word height.
    fn h(&self) -> f32 {
        let mut hs: Vec<f32> = self.words.iter().map(Word::h).collect();
        hs.sort_by(f32::total_cmp);
        hs.get(hs.len() / 2).copied().unwrap_or(10.0)
    }
    fn text(&self) -> String {
        self.words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
    /// Gap that separates cells.
    fn cell_gap(&self) -> f32 {
        (self.h() * 1.5).max(6.0)
    }
}

/// Groups word boxes (normalized 0..1) into lines in points.
fn lines_from_words(words: &[WordBox], width_pt: f32, height_pt: f32) -> Vec<Line> {
    let mut ws: Vec<Word> = words
        .iter()
        .filter(|w| !w.text.trim().is_empty())
        .map(|w| Word {
            text: w.text.trim().to_owned(),
            x0: w.x * width_pt,
            x1: (w.x + w.w) * width_pt,
            y0: w.y * height_pt,
            y1: (w.y + w.h) * height_pt,
        })
        .collect();
    ws.sort_by(|a, b| a.yc().total_cmp(&b.yc()).then(a.x0.total_cmp(&b.x0)));
    let mut lines: Vec<Line> = Vec::new();
    for w in ws {
        match lines.last_mut() {
            // The larger height: a dash or dot has a tiny box.
            Some(l) if (w.yc() - l.yc()).abs() <= 0.5 * w.h().max(l.h()) => l.words.push(w),
            _ => lines.push(Line {
                words: vec![w],
                geometry: true,
                col: 0,
            }),
        }
    }
    for l in &mut lines {
        l.words.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    }
    lines
}

/// Lines of a page text without geometry (one pseudo-word per word, laid out
/// on a 1-point grid so that nothing looks like a column gap).
fn lines_from_text(text: &str) -> Vec<Line> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            let y = i as f32 * 12.0;
            let mut x = 0.0;
            let words = l
                .split_whitespace()
                .map(|t| {
                    let w = Word {
                        text: t.to_owned(),
                        x0: x,
                        x1: x + t.chars().count() as f32 * 0.1,
                        y0: y,
                        y1: y + 10.0,
                    };
                    x = w.x1 + 0.2;
                    w
                })
                .collect();
            Line {
                words,
                geometry: false,
                col: 0,
            }
        })
        .collect()
}

/// A line that starts with a code followed by text.
#[derive(Debug, Clone)]
struct Row {
    line: usize,
    /// Whether the code is a display code (`dE`, `4C`), not one
    /// [`extract_codes`] reports.
    display: bool,
    code: String,
    /// Left and right edge of the code's words.
    code_x0: f32,
    code_x1: f32,
    /// Text cells after the code.
    cells: Vec<Vec<Word>>,
    /// Whether the code stands in a cell of its own (a gap follows it).
    code_cell: bool,
}

/// Characters a code's word may carry after the code (`E24:`, `E24)`).
fn is_trailing_punct(c: char) -> bool {
    matches!(c, ':' | '.' | ')' | ']' | '–' | '—' | '-' | '=' | '|' | '*')
}

fn letters(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphabetic()).count()
}

/// Whether a cell holds nothing but one code (`S12`, `F 05`).
fn is_lone_code(cell: &[Word]) -> bool {
    let text = join(cell);
    let text = text.trim_end_matches(is_trailing_punct);
    extract_codes(text)
        .first()
        .is_some_and(|c| c.raw == text && letters(text) <= 4)
}

/// How many of the line's words a code at its start covers: their texts
/// joined with single spaces start with the code (the last may carry
/// punctuation such as ':'). `None` when the code does not end at a word's
/// end, or (with geometry) a cell gap lies between its words: `E1 | F2 |
/// meaning` is a display code and a service code, not the two-part `E1 F2`.
fn covered_words(line: &Line, raw: &str) -> Option<usize> {
    let mut covered = String::new();
    let mut n = 0;
    for w in &line.words {
        if covered.len() >= raw.len() {
            break;
        }
        if !covered.is_empty() {
            covered.push(' ');
        }
        covered.push_str(&w.text);
        n += 1;
    }
    let rest_of_word = covered.get(raw.len()..)?;
    if !rest_of_word.chars().all(is_trailing_punct) {
        return None;
    }
    let gap = line.cell_gap();
    let split = line.geometry && line.words[..n].windows(2).any(|p| p[1].x0 - p[0].x1 > gap);
    (!split).then_some(n)
}

/// The code row a line forms, if any. With `display`, a line whose first
/// word is a short display code written like one (`dE`, `4C`, `L`, see
/// [`manualhive_core::query_display_code_key`]) standing in a cell of its
/// own (word boxes needed) starts a row too (marked `display`).
fn code_row(index: usize, line: &Line, display: bool) -> Option<Row> {
    let text = line.text();
    let gap = line.cell_gap();
    let found = extract_codes(&text)
        .into_iter()
        .take(2)
        .filter(|c| text.starts_with(&c.raw))
        .find_map(|c| covered_words(line, &c.raw).map(|n| (c.raw, n)));
    let (code, n, display) = match found {
        Some((code, n)) => (code, n, false),
        None if display && line.geometry => {
            let first = line.words.first()?;
            let raw = first.text.trim_end_matches(is_trailing_punct);
            query_display_code_key(raw)?;
            if !line.words.get(1).is_some_and(|w| w.x0 - first.x1 > gap) {
                return None;
            }
            (raw.to_owned(), 1, true)
        }
        None => return None,
    };
    // "E24, the filters…" is prose.
    if text[code.len()..].starts_with(',') {
        return None;
    }
    let rest: Vec<Word> = line.words[n..].to_vec();
    if !rest.iter().any(|w| letters(&w.text) >= 3) {
        return None;
    }
    let code_words = &line.words[..n];
    let code_x0 = code_words.first()?.x0;
    let code_x1 = code_words.last()?.x1;
    let code_cell = line.geometry && rest.first().is_some_and(|w| w.x0 - code_x1 > gap);
    let mut cells: Vec<Vec<Word>> = Vec::new();
    for w in rest {
        match cells.last_mut() {
            Some(cell) if !line.geometry || cell.last().is_some_and(|p| w.x0 - p.x1 <= gap) => {
                cell.push(w)
            }
            _ => cells.push(vec![w]),
        }
    }
    // A second code column ("display code | service code | meaning"):
    // a cell that is only a code is not the meaning.
    while cells.len() >= 2 && is_lone_code(&cells[0]) {
        cells.remove(0);
    }
    Some(Row {
        line: index,
        display,
        code,
        code_x0,
        code_x1,
        cells,
        code_cell,
    })
}

/// Where further code columns start (tables side by side): the left edge
/// of a code that starts a cell after the first one (a cell gap before it,
/// text after it) at about the same position on at least
/// [`MIN_TABLE_ROWS`] lines, where the part of each of those lines to its
/// left is itself a code row and those left codes share a position too (a
/// genuine table on each side). A position where the code rows of the
/// table on the left more often start a plain text cell (their meaning or
/// remedy column, some cells of which happen to start with a code) is not
/// a column. Sorted, left to right.
fn code_columns(lines: &[Line]) -> Vec<f32> {
    // (x, line height, left code x) of every code that starts a later cell
    // whose left part is a code row.
    let mut starts: Vec<(f32, f32, f32)> = Vec::new();
    // (x, line height) of later cells on code rows that start with text.
    let mut text_starts: Vec<(f32, f32)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.geometry {
            continue;
        }
        let gap = line.cell_gap();
        for k in 1..line.words.len() {
            if line.words[k].x0 - line.words[k - 1].x1 <= gap {
                continue;
            }
            let left = Line {
                words: line.words[..k].to_vec(),
                geometry: true,
                col: 0,
            };
            let Some(left_row) = code_row(i, &left, false) else {
                continue;
            };
            let part = Line {
                words: line.words[k..].to_vec(),
                geometry: true,
                col: 0,
            };
            if code_row(i, &part, false).is_some() {
                starts.push((line.words[k].x0, line.h(), left_row.code_x0));
            } else {
                text_starts.push((line.words[k].x0, line.h()));
            }
        }
    }
    let mut cols: Vec<f32> = Vec::new();
    for &(x, h, lx) in &starts {
        let tol = h.max(4.0) * 1.5;
        let near = starts
            .iter()
            .filter(|(o, _, ol)| (o - x).abs() <= tol && (ol - lx).abs() <= tol)
            .count();
        let text = text_starts
            .iter()
            .filter(|(o, _)| (o - x).abs() <= tol)
            .count();
        if near >= MIN_TABLE_ROWS && near > 2 * text && !cols.iter().any(|c| (c - x).abs() <= tol) {
            cols.push(x);
        }
    }
    cols.sort_by(f32::total_cmp);
    cols
}

/// Splits lines at the code columns ([`code_columns`]): the words from a
/// column's start on become a line of that column, when a cell gap
/// separates them from the words before (prose running across the page is
/// left whole). The parts of one line stay next to each other, left first.
fn split_columns(lines: Vec<Line>) -> Vec<Line> {
    let cols = code_columns(&lines);
    if cols.is_empty() {
        return lines;
    }
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if !line.geometry {
            out.push(line);
            continue;
        }
        let tol = line.h().max(4.0) * 1.5;
        let gap = line.cell_gap();
        let mut rest = line;
        let mut parts: Vec<Line> = Vec::new();
        for (c, &x) in cols.iter().enumerate().rev() {
            let at = rest.words.iter().position(|w| w.x0 >= x - tol);
            let Some(at) = at else { continue };
            if at > 0 && rest.words[at].x0 - rest.words[at - 1].x1 <= gap {
                continue;
            }
            let right = rest.words.split_off(at);
            parts.push(Line {
                words: right,
                geometry: true,
                col: c + 1,
            });
            if rest.words.is_empty() {
                break;
            }
        }
        if !rest.words.is_empty() {
            parts.push(rest);
        }
        parts.reverse();
        out.extend(parts);
    }
    out
}

fn join(words: &[Word]) -> String {
    words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Joins text parts with spaces, mending words hyphenated at a line end
/// ("Wasser-" + "hahn" → "Wasserhahn").
fn join_parts(parts: &[String]) -> String {
    let mut out = String::new();
    for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if out.ends_with('-')
            && out.chars().rev().nth(1).is_some_and(char::is_alphabetic)
            && p.chars().next().is_some_and(char::is_lowercase)
        {
            out.pop();
        } else if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(p);
    }
    out
}

/// Trims separators and spaces around a meaning or remedy.
fn tidy(s: &str) -> String {
    s.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '–' | '—' | '-' | ':' | '|' | '=' | ';' | '•')
    })
    .to_owned()
}

/// Splits a one-column text into meaning and remedy at the first dash or
/// sentence end (see the module docs).
fn split_text(text: &str) -> (String, String) {
    let mut best: Option<(usize, usize)> = None; // (meaning end, remedy start)
    for sep in [" – ", " — ", " - "] {
        if let Some(i) = text.find(sep)
            && best.is_none_or(|(b, _)| i < b)
        {
            best = Some((i, i + sep.len()));
        }
    }
    // A sentence end: ". " then an uppercase letter, after a word of at least
    // three letters (not "z. B." or "ca. 5").
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        if best.is_some_and(|(b, _)| i >= b) {
            break;
        }
        if c != '.' {
            continue;
        }
        let next_upper = chars.get(k + 1).is_some_and(|&(_, s)| s == ' ')
            && chars.get(k + 2).is_some_and(|&(_, u)| u.is_uppercase());
        let word_len = chars[..k]
            .iter()
            .rev()
            .take_while(|&&(_, ch)| ch.is_alphabetic())
            .count();
        if next_upper && word_len >= 3 {
            best = Some((i, chars[k + 2].0));
            break;
        }
    }
    match best {
        Some((end, start)) => (tidy(&text[..end]), tidy(&text[start..])),
        None => (tidy(text.trim_end_matches('.')), String::new()),
    }
}

/// Suggested code cards from one page's word boxes (preferred) or text.
/// `width_pt`/`height_pt` scale the normalized boxes (A4 when unknown).
pub fn extract_cards(
    text: &str,
    words: &[WordBox],
    width_pt: Option<f64>,
    height_pt: Option<f64>,
) -> Vec<ExtractedCard> {
    if words.len() > MAX_WORDS {
        return Vec::new();
    }
    let lines = if words.is_empty() {
        lines_from_text(text)
    } else {
        let w = width_pt
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(595.0) as f32;
        let h = height_pt
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(842.0) as f32;
        split_columns(lines_from_words(words, w, h))
    };
    let all: Vec<Row> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| code_row(i, l, true))
        .collect();
    // Rows count when enough of them share the code column.
    let tol = |row: &Row| lines[row.line].h().max(4.0) * 1.5;
    // Display codes (`dE`, `4C`) only in a table that has ordinary codes
    // too (`E2`, `F-03`), or on a page that speaks of errors or codes;
    // single letters (`L`) only in the former: a legend (`A`, `RQ`, `GO`,
    // `F`) is neither.
    let keyword = has_error_code_keyword(text);
    let candidates: Vec<Row> = all
        .iter()
        .filter(|r| {
            !r.display
                || (keyword && r.code.len() > 1)
                || all
                    .iter()
                    .any(|o| !o.display && (o.code_x0 - r.code_x0).abs() <= tol(r))
        })
        .cloned()
        .collect();
    let rows: Vec<&Row> = candidates
        .iter()
        .filter(|r| {
            candidates
                .iter()
                .filter(|o| (o.code_x0 - r.code_x0).abs() <= tol(r))
                .count()
                >= MIN_TABLE_ROWS
        })
        .collect();
    let starts: Vec<usize> = candidates.iter().map(|r| r.line).collect();
    let mut out = Vec::new();
    for row in rows.into_iter().take(MAX_CARDS) {
        let first = &lines[row.line];
        let h = first.h();
        // Where the remedy column starts (two or more text columns).
        let remedy_x = (row.cells.len() >= 2).then(|| row.cells[1][0].x0);
        let mut meaning_parts = vec![join(&row.cells[0])];
        let mut remedy_parts: Vec<String> = row.cells[1..].iter().map(|c| join(c)).collect();
        let mut prev_yc = first.yc();
        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(row.line + 1)
            .filter(|(_, l)| l.col == first.col)
            .take(MAX_CONTINUATION_LINES)
        {
            if starts.contains(&index) {
                break;
            }
            if line.geometry {
                let close = line.yc() - prev_yc <= h * 2.6;
                let not_larger = line.h() <= h * 1.4;
                let indented = if row.code_cell {
                    line.x0() > row.code_x1
                } else {
                    line.x0() > row.code_x0 + h * 0.5
                };
                if !(close && not_larger && indented) {
                    break;
                }
            } else {
                // Without geometry, only the next line (no blank line in
                // between) continues a row, when it goes on in lowercase.
                let next = line.yc() - prev_yc <= 12.5;
                let lower = line.text().chars().next().is_some_and(char::is_lowercase);
                if !(next && lower) {
                    break;
                }
            }
            prev_yc = line.yc();
            match remedy_x {
                Some(rx) => {
                    let (m, r): (Vec<Word>, Vec<Word>) = line
                        .words
                        .iter()
                        .cloned()
                        .partition(|w| w.x0 < rx - h * 0.5);
                    if !m.is_empty() {
                        meaning_parts.push(join(&m));
                    }
                    if !r.is_empty() {
                        remedy_parts.push(join(&r));
                    }
                }
                None => meaning_parts.push(line.text()),
            }
        }
        let (meaning, remedy) = if remedy_x.is_some() {
            (
                tidy(&join_parts(&meaning_parts)),
                tidy(&join_parts(&remedy_parts)),
            )
        } else {
            split_text(&join_parts(&meaning_parts))
        };
        if meaning.is_empty() && remedy.is_empty() {
            continue;
        }
        out.push(ExtractedCard {
            code: row.code.clone(),
            meaning,
            remedy,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A word box at `(x, y)` points on an A4 page, 12 pt type.
    fn wb(t: &str, x: f32, y: f32) -> WordBox {
        let w = t.chars().count() as f32 * 6.0;
        WordBox {
            text: t.into(),
            x: x / 595.0,
            y: y / 842.0,
            w: w / 595.0,
            h: 9.0 / 842.0,
        }
    }

    /// Words of `text` laid out from `x` at `y`, 6 pt per char, 3 pt spaces.
    fn words(text: &str, x: f32, y: f32) -> Vec<WordBox> {
        let mut out = Vec::new();
        let mut cx = x;
        for t in text.split_whitespace() {
            out.push(wb(t, cx, y));
            cx += t.chars().count() as f32 * 6.0 + 3.0;
        }
        out
    }

    fn cards(ws: &[WordBox]) -> Vec<(String, String, String)> {
        extract_cards("", ws, Some(595.0), Some(842.0))
            .into_iter()
            .map(|c| (c.code, c.meaning, c.remedy))
            .collect()
    }

    fn t(c: &str, m: &str, r: &str) -> (String, String, String) {
        (c.into(), m.into(), r.into())
    }

    #[test]
    fn three_column_table_with_multi_line_remedies() {
        let mut ws = words("Code Meaning Remedy", 72.0, 100.0);
        ws.extend(words("E24", 72.0, 120.0));
        ws.extend(words("Drain blocked", 130.0, 120.0));
        ws.extend(words("Clean the filters and", 300.0, 120.0));
        ws.extend(words("the drain pump.", 300.0, 134.0));
        ws.extend(words("Err 5", 72.0, 160.0));
        ws.extend(words("Door open", 130.0, 160.0));
        ws.extend(words("Close the door.", 300.0, 160.0));
        ws.extend(words("F-03", 72.0, 190.0));
        ws.extend(words("Heater", 130.0, 190.0));
        ws.extend(words("fault", 130.0, 204.0));
        ws.extend(words("Call service.", 300.0, 190.0));
        // Prose after the table (at the margin) is not a continuation.
        ws.extend(words("Keep the manual for future reference.", 72.0, 240.0));
        assert_eq!(
            cards(&ws),
            [
                t(
                    "E24",
                    "Drain blocked",
                    "Clean the filters and the drain pump."
                ),
                t("Err 5", "Door open", "Close the door."),
                t("F-03", "Heater fault", "Call service."),
            ]
        );
    }

    #[test]
    fn one_text_column_splits_at_dash_or_sentence() {
        let mut ws = Vec::new();
        ws.extend(words(
            "E24 Drain blocked. Clean the filters and the drain pump.",
            72.0,
            100.0,
        ));
        ws.extend(words(
            "E15 Water protection system has triggered.",
            72.0,
            118.0,
        ));
        ws.extend(words(
            "E2 Wasserzulauf gestört – Wasserhahn öffnen",
            72.0,
            136.0,
        ));
        assert_eq!(
            cards(&ws),
            [
                t(
                    "E24",
                    "Drain blocked",
                    "Clean the filters and the drain pump."
                ),
                t("E15", "Water protection system has triggered", ""),
                t("E2", "Wasserzulauf gestört", "Wasserhahn öffnen"),
            ]
        );
    }

    #[test]
    fn prose_mentions_are_not_cards() {
        let mut ws = Vec::new();
        ws.extend(words("Press E to start the programme.", 72.0, 100.0));
        ws.extend(words(
            "If the display shows E24, the filters are",
            72.0,
            118.0,
        ));
        ws.extend(words("E24, clean them under running water.", 72.0, 136.0));
        ws.extend(words("M6 x 20 screws hold the panel.", 72.0, 154.0));
        ws.extend(words("230V 50Hz mains supply required.", 72.0, 172.0));
        // A single line starting with a code is not a table.
        ws.extend(words("F05 means the pump is blocked.", 72.0, 190.0));
        assert!(cards(&ws).is_empty(), "{:?}", cards(&ws));
    }

    #[test]
    fn text_without_word_boxes() {
        let text = "Fehlercodes\nE01 Wasserzulauf gestört – Wasserhahn öffnen\n\
                    E24 Pumpe blockiert – Flusensieb reinigen\nSeite 2";
        let got: Vec<_> = extract_cards(text, &[], None, None)
            .into_iter()
            .map(|c| (c.code, c.meaning, c.remedy))
            .collect();
        assert_eq!(
            got,
            [
                t("E01", "Wasserzulauf gestört", "Wasserhahn öffnen"),
                t("E24", "Pumpe blockiert", "Flusensieb reinigen"),
            ]
        );
    }

    #[test]
    fn two_tables_side_by_side_are_read_as_two_columns() {
        let mut ws = words("Error codes", 50.0, 80.0);
        ws.extend(words("E01", 50.0, 100.0));
        ws.extend(words("No water supply. Open the tap.", 80.0, 100.0));
        ws.extend(words("E07", 310.0, 100.0));
        ws.extend(words("Door open. Close the door.", 340.0, 100.0));
        ws.extend(words("E02", 50.0, 122.0));
        ws.extend(words("Pump blocked. Clean the", 80.0, 122.0));
        ws.extend(words("filter.", 80.0, 134.0));
        ws.extend(words("E08", 310.0, 122.0));
        ws.extend(words("Motor overload. Reduce", 340.0, 122.0));
        ws.extend(words("the load.", 340.0, 134.0));
        ws.extend(words("E03", 50.0, 156.0));
        ws.extend(words("Heater fault. Call service.", 80.0, 156.0));
        ws.extend(words("E09", 310.0, 156.0));
        ws.extend(words("Low pressure. Check the hose.", 340.0, 156.0));
        // Prose across the page after the table stays whole.
        ws.extend(words(
            "Keep this manual near the appliance for future reference please.",
            50.0,
            200.0,
        ));
        let got = cards(&ws);
        assert_eq!(
            got,
            [
                t("E01", "No water supply", "Open the tap."),
                t("E07", "Door open", "Close the door."),
                t("E02", "Pump blocked", "Clean the filter."),
                t("E08", "Motor overload", "Reduce the load."),
                t("E03", "Heater fault", "Call service."),
                t("E09", "Low pressure", "Check the hose."),
            ],
            "{got:?}"
        );
        // One line with a second code is not a second column.
        let mut ws = words("E01 No water supply. Open the tap.", 50.0, 100.0);
        ws.extend(words("E07 Door open.", 310.0, 100.0));
        ws.extend(words("E02 Pump blocked. Clean the filter.", 50.0, 122.0));
        let got = cards(&ws);
        let codes: Vec<&str> = got.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(codes, ["E01", "E02"], "{got:?}");
    }

    /// A programme table ("Cottons | P1 Intensive wash cycle")
    /// has codes aligned in a later cell, but the part to their left is
    /// no code row: no column, no P1–P3 cards.
    #[test]
    fn programme_tables_are_not_code_columns() {
        let mut ws = words("Programme overview", 50.0, 80.0);
        for (i, (name, rest)) in [
            ("Cottons", "P1 Intensive wash cycle"),
            ("Synthetics", "P2 Gentle wash cycle"),
            ("Wool", "P3 Cold hand wash"),
        ]
        .iter()
        .enumerate()
        {
            let y = 100.0 + 20.0 * i as f32;
            ws.extend(words(name, 50.0, y));
            ws.extend(words(rest, 200.0, y));
        }
        assert!(cards(&ws).is_empty(), "{:?}", cards(&ws));
    }

    /// "display code | service code | meaning": the service codes do not
    /// start a second table, and the E-codes keep their cards with the
    /// meaning (not the service code).
    #[test]
    fn a_service_code_column_is_not_a_second_table() {
        let mut ws = words("Display Service Meaning", 50.0, 80.0);
        for (i, (c, s, m)) in [
            ("E01", "S12", "No water supply"),
            ("E02", "S14", "Drain pump blocked"),
            ("E03", "S20", "Heater fault"),
        ]
        .iter()
        .enumerate()
        {
            let y = 100.0 + 20.0 * i as f32;
            ws.extend(words(c, 50.0, y));
            ws.extend(words(s, 130.0, y));
            ws.extend(words(m, 210.0, y));
        }
        assert_eq!(
            cards(&ws),
            [
                t("E01", "No water supply", ""),
                t("E02", "Drain pump blocked", ""),
                t("E03", "Heater fault", ""),
            ]
        );
    }

    /// A remedy cell that starts with a code on two rows (of four) is the
    /// remedy column, not a second table: no spurious E05 cards, and E01
    /// keeps its remedy.
    #[test]
    fn remedy_cells_starting_with_a_code_are_not_a_second_table() {
        let mut ws = words("Code Meaning Remedy", 50.0, 80.0);
        for (i, (c, m, r)) in [
            (
                "E01",
                "Pump blocked",
                "E05 follows if the filter stays dirty",
            ),
            ("E02", "Door open", "Close the door firmly"),
            ("E03", "Heater fault", "E05 shows after three attempts"),
            ("E04", "Water leak", "Unplug the appliance"),
        ]
        .iter()
        .enumerate()
        {
            let y = 100.0 + 20.0 * i as f32;
            ws.extend(words(c, 50.0, y));
            ws.extend(words(m, 110.0, y));
            ws.extend(words(r, 260.0, y));
        }
        let got = cards(&ws);
        let codes: Vec<&str> = got.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(codes, ["E01", "E02", "E03", "E04"], "{got:?}");
        assert_eq!(
            got[0],
            t(
                "E01",
                "Pump blocked",
                "E05 follows if the filter stays dirty"
            )
        );
    }

    #[test]
    fn hyphenated_continuations_are_joined() {
        assert_eq!(
            join_parts(&["Den Wasser-".into(), "hahn öffnen".into()]),
            "Den Wasserhahn öffnen"
        );
        assert_eq!(
            join_parts(&["E-".into(), "Codes".into()]),
            "E- Codes",
            "uppercase continues a word list, not a hyphenated word"
        );
    }

    fn cards_on(text: &str, ws: &[WordBox]) -> Vec<(String, String, String)> {
        extract_cards(text, ws, Some(595.0), Some(842.0))
            .into_iter()
            .map(|c| (c.code, c.meaning, c.remedy))
            .collect()
    }

    #[test]
    fn display_codes_in_a_code_table() {
        let rows = [
            ("dE", "The door is not closed. Close the door."),
            ("UE", "The load is out of balance."),
            ("4C", "Water supply problem. Open the tap."),
            ("L", "The child lock is on."),
        ];
        let mut ws = words("Error messages", 72.0, 80.0);
        for (i, (c, m)) in rows.iter().enumerate() {
            let y = 110.0 + i as f32 * 18.0;
            ws.extend(words(c, 72.0, y));
            ws.extend(words(m, 130.0, y));
        }
        let text = "Error messages\n...";
        let got = cards_on(text, &ws);
        let codes: Vec<&str> = got.iter().map(|c| c.0.as_str()).collect();
        // `L` alone is not taken: single letters need ordinary codes in the
        // same table (see below).
        assert_eq!(codes, ["dE", "UE", "4C"], "{got:?}");
        assert_eq!(got[0].1, "The door is not closed");
        // The same rows on a page that does not speak of codes (a figure
        // legend: "A  Control panel") are not cards.
        let mut legend = words("Overview", 72.0, 80.0);
        for (i, (c, m)) in [
            ("A", "Control panel"),
            ("B", "Door handle"),
            ("C", "Rating plate"),
        ]
        .iter()
        .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            legend.extend(words(c, 72.0, y));
            legend.extend(words(m, 130.0, y));
        }
        assert!(cards_on("Overview\nA Control panel", &legend).is_empty());
        // Nor a control-panel legend whose page mentions the display.
        let mut panel = words("Control panel", 72.0, 80.0);
        for (i, (c, m)) in [
            ("RQ", "Rapid heating"),
            ("GO", "Start the programme"),
            ("F", "Fan"),
        ]
        .iter()
        .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            panel.extend(words(c, 72.0, y));
            panel.extend(words(m, 130.0, y));
        }
        assert!(cards_on("Control panel\nThe display shows the time.", &panel).is_empty());
        // Single letters need ordinary codes beside them, even on a page
        // that mentions errors (a parts legend: "F  Cuff", "L  Tube").
        let mut parts = words("Components (error indicator on page 9)", 72.0, 80.0);
        for (i, (c, m)) in [("F", "Arm cuff"), ("L", "Air tube"), ("H", "Main unit")]
            .iter()
            .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            parts.extend(words(c, 72.0, y));
            parts.extend(words(m, 130.0, y));
        }
        assert!(cards_on("Components (error indicator on page 9)", &parts).is_empty());
        // A hob's indications: single letters next to ordinary codes, on a
        // page that only says "display".
        let mut hob = words("Display indications", 72.0, 80.0);
        for (i, (c, m)) in [
            ("U", "There is no pan on the cooking zone."),
            ("L", "The child safety device is on."),
            ("E2", "The cooking zone is too hot."),
        ]
        .iter()
        .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            hob.extend(words(c, 72.0, y));
            hob.extend(words(m, 130.0, y));
        }
        let codes: Vec<String> = cards_on("Display indications", &hob)
            .into_iter()
            .map(|c| c.0)
            .collect();
        assert_eq!(codes, ["U", "L", "E2"]);
        // Nor display-code-shaped words that start prose lines (no cell gap).
        let mut prose = words("Error messages", 72.0, 80.0);
        prose.extend(words("UE means the load is out of balance.", 72.0, 110.0));
        prose.extend(words("dE means the door is open.", 72.0, 128.0));
        assert!(cards_on("Error messages", &prose).is_empty());
    }

    #[test]
    fn two_part_codes_are_one_card() {
        let mut ws = words("Troubleshooting: error codes", 72.0, 80.0);
        for (i, (c, m)) in [
            ("F5 E1", "The door is not locked. Close the door."),
            ("F9 E1", "Drain pump fault. Clean the filter."),
        ]
        .iter()
        .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            ws.extend(words(c, 72.0, y));
            ws.extend(words(m, 130.0, y));
        }
        let codes: Vec<String> = cards_on("", &ws).into_iter().map(|c| c.0).collect();
        assert_eq!(codes, ["F5 E1", "F9 E1"]);
        // A display code and a service code in cells of their own are not
        // one two-part code: the row's code is the first.
        let mut ws = Vec::new();
        for (i, (c, s, m)) in [
            ("E1", "F2", "Sensor fault. Call service."),
            ("E3", "H4", "Pump fault. Call service."),
        ]
        .iter()
        .enumerate()
        {
            let y = 110.0 + i as f32 * 18.0;
            ws.extend(words(c, 72.0, y));
            ws.extend(words(s, 130.0, y));
            ws.extend(words(m, 190.0, y));
        }
        let codes: Vec<String> = cards_on("", &ws).into_iter().map(|c| c.0).collect();
        assert_eq!(codes, ["E1", "E3"]);
    }
}
