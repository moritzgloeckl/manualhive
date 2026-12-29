//! Anchoring annotations to page text.
//!
//! A highlight covers a run of words; a sticky note sits next to one word.
//! Both are stored with the words they cover (`quote`), a little of the
//! page text before and after (`prefix`, `suffix`) and where that text
//! started (`pos`), all measured in the page's *compact text*: the words'
//! characters in reading order without any whitespace. Whitespace is left
//! out because extraction and OCR disagree most about it (line breaks,
//! hyphenation, spacing); letters are compared case-insensitively.
//!
//! After the page is re-processed (re-OCR, new text extraction) the quote
//! is looked for again ([`resolve`]); among several places the one whose
//! surroundings match best wins, then the one nearest the old place. When
//! the quote is gone the caller keeps the stored position and marks the
//! annotation approximate.

use serde::{Deserialize, Serialize};

use crate::pages::WordBox;

/// Characters of page text kept before and after an anchor.
pub const CONTEXT_CHARS: usize = 32;
/// Most boxes stored for one highlight (one per line).
pub const MAX_RECTS: usize = 200;

/// A box on the page, normalized to 0..1 (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn of(w: &WordBox) -> Rect {
        Rect {
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
        }
    }

    fn union(self, o: Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let r = (self.x + self.w).max(o.x + o.w);
        let b = (self.y + self.h).max(o.y + o.h);
        Rect {
            x,
            y,
            w: r - x,
            h: b - y,
        }
    }
}

/// Where an annotation is in the page text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextAnchor {
    /// The covered words, joined by single spaces.
    pub quote: String,
    /// Up to [`CONTEXT_CHARS`] compact characters before the quote.
    pub prefix: String,
    /// Up to [`CONTEXT_CHARS`] compact characters after the quote.
    pub suffix: String,
    /// Index of the quote's first character in the compact text.
    pub pos: i64,
}

/// One character comparison key: the first character of its lower case.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The compact text of a page: its words without whitespace.
struct Compact {
    /// As written.
    raw: Vec<char>,
    /// [`fold`]ed, as a string (searched) ...
    folded: String,
    /// ... with the byte offset of each character in it.
    offsets: Vec<usize>,
    /// The word each character belongs to.
    word: Vec<usize>,
}

impl Compact {
    fn new(words: &[WordBox]) -> Compact {
        let mut c = Compact {
            raw: Vec::new(),
            folded: String::new(),
            offsets: Vec::new(),
            word: Vec::new(),
        };
        for (i, w) in words.iter().enumerate() {
            for ch in w.text.chars().filter(|ch| !ch.is_whitespace()) {
                c.raw.push(ch);
                c.offsets.push(c.folded.len());
                c.folded.push(fold(ch));
                c.word.push(i);
            }
        }
        c
    }

    fn len(&self) -> usize {
        self.raw.len()
    }

    /// The character index at byte offset `byte` of [`Compact::folded`].
    fn index_at(&self, byte: usize) -> usize {
        self.offsets.partition_point(|&o| o < byte)
    }

    fn slice(&self, from: usize, to: usize) -> String {
        self.raw[from.min(self.len())..to.min(self.len())]
            .iter()
            .collect()
    }
}

fn folded(s: &str) -> Vec<char> {
    s.chars().filter(|c| !c.is_whitespace()).map(fold).collect()
}

/// The anchor of words `from..to` (half-open) of a page, or `None` when the
/// range is empty, out of bounds or has no characters.
pub fn anchor_words(words: &[WordBox], from: usize, to: usize) -> Option<TextAnchor> {
    if from >= to || to > words.len() {
        return None;
    }
    let c = Compact::new(words);
    let start = c.word.partition_point(|&w| w < from);
    let end = c.word.partition_point(|&w| w < to);
    if start == end {
        return None;
    }
    let quote = words[from..to]
        .iter()
        .map(|w| w.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Some(TextAnchor {
        quote,
        prefix: c.slice(start.saturating_sub(CONTEXT_CHARS), start),
        suffix: c.slice(end, end + CONTEXT_CHARS),
        pos: i64::try_from(start).unwrap_or(i64::MAX),
    })
}

/// Finds `anchor` in the page's words: the word range (half-open) it covers
/// now, or `None` when its quote is no longer on the page.
pub fn resolve(words: &[WordBox], anchor: &TextAnchor) -> Option<(usize, usize)> {
    let quote: String = folded(&anchor.quote).into_iter().collect();
    if quote.is_empty() {
        return None;
    }
    let c = Compact::new(words);
    let qlen = quote.chars().count();
    let prefix = folded(&anchor.prefix);
    let suffix = folded(&anchor.suffix);
    let chars: Vec<char> = c.folded.chars().collect();
    let mut best: Option<(usize, i64, usize)> = None; // (score, -distance, start)
    let mut from = 0;
    while let Some(at) = c.folded[from..].find(&quote) {
        let byte = from + at;
        let start = c.index_at(byte);
        let end = start + qlen;
        let before = prefix
            .iter()
            .rev()
            .zip(chars[..start].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let after = suffix
            .iter()
            .zip(chars[end.min(chars.len())..].iter())
            .take_while(|(a, b)| a == b)
            .count();
        let distance = (i64::try_from(start).unwrap_or(i64::MAX) - anchor.pos).abs();
        let candidate = (before + after, -distance, start);
        if best.is_none_or(|b| (candidate.0, candidate.1) > (b.0, b.1)) {
            best = Some(candidate);
        }
        // Overlapping places count too: go on one character later.
        from = byte + c.folded[byte..].chars().next().map_or(1, char::len_utf8);
        if from >= c.folded.len() {
            break;
        }
    }
    let (_, _, start) = best?;
    let end = start + qlen;
    Some((c.word[start], c.word[end - 1] + 1))
}

/// The boxes of words `from..to`: one per line (words whose boxes overlap
/// vertically by half their height join a line), at most [`MAX_RECTS`].
pub fn rects_for(words: &[WordBox], from: usize, to: usize) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for w in words.get(from..to.min(words.len())).unwrap_or(&[]) {
        if w.text.trim().is_empty() || !(w.w > 0.0 && w.h > 0.0) {
            continue;
        }
        let r = Rect::of(w);
        if let Some(last) = out.last_mut() {
            let overlap = (last.y + last.h).min(r.y + r.h) - last.y.max(r.y);
            if overlap >= 0.5 * last.h.min(r.h) && r.x >= last.x - r.h {
                *last = last.union(r);
                continue;
            }
        }
        if out.len() == MAX_RECTS {
            break;
        }
        out.push(r);
    }
    out
}

/// The word whose box is nearest to point `(x, y)` (0 inside a box), if the
/// page has words.
pub fn nearest_word(words: &[WordBox], x: f32, y: f32) -> Option<usize> {
    let distance = |w: &WordBox| {
        let dx = (w.x - x).max(0.0).max(x - (w.x + w.w));
        let dy = (w.y - y).max(0.0).max(y - (w.y + w.h));
        dx * dx + dy * dy
    };
    words
        .iter()
        .enumerate()
        .filter(|(_, w)| !w.text.trim().is_empty())
        .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(y: f32, text: &str) -> Vec<WordBox> {
        let mut x = 0.05;
        text.split(' ')
            .map(|t| {
                let w = 0.012 * t.chars().count() as f32;
                let b = WordBox {
                    text: t.into(),
                    x,
                    y,
                    w,
                    h: 0.02,
                };
                x += w + 0.01;
                b
            })
            .collect()
    }

    fn page(lines: &[&str]) -> Vec<WordBox> {
        lines
            .iter()
            .enumerate()
            .flat_map(|(i, l)| line(0.1 + 0.04 * i as f32, l))
            .collect()
    }

    fn texts(words: &[WordBox], (a, b): (usize, usize)) -> String {
        words[a..b]
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn a_range_is_anchored_with_its_context() {
        let w = page(&["Descale the machine every month", "Use the descaler only"]);
        let a = anchor_words(&w, 1, 3).unwrap();
        assert_eq!(a.quote, "the machine");
        assert_eq!(a.prefix, "Descale");
        assert!(a.suffix.starts_with("everymonthUsethe"));
        assert_eq!(a.pos, 7);
        assert_eq!(resolve(&w, &a), Some((1, 3)));
        assert!(anchor_words(&w, 3, 3).is_none());
        assert!(anchor_words(&w, 2, 99).is_none());
    }

    #[test]
    fn the_same_words_twice_are_told_apart_by_their_context() {
        let w = page(&["Press the button now.", "Then press the button again."]);
        let second = anchor_words(&w, 6, 8).unwrap();
        assert_eq!(second.quote, "the button");
        assert_eq!(resolve(&w, &second), Some((6, 8)));
        let first = anchor_words(&w, 1, 3).unwrap();
        assert_eq!(resolve(&w, &first), Some((1, 3)));
    }

    /// Re-OCR changed spacing, case, line breaks and the words before:
    /// the highlight follows its text to the new word positions.
    #[test]
    fn anchors_follow_their_text_after_re_ocr() {
        let before = page(&[
            "Error E24: the drain is blocked.",
            "Clean the filter and restart.",
        ]);
        let a = anchor_words(&before, 6, 9).unwrap();
        assert_eq!(a.quote, "Clean the filter");
        // New OCR: a heading came in, the words split differently and the
        // case changed.
        let after = page(&[
            "Troubleshooting",
            "Error E 24 : the drain is blocked .",
            "CLEAN THE fil ter and restart.",
        ]);
        let (from, to) = resolve(&after, &a).expect("found again");
        assert_eq!(texts(&after, (from, to)), "CLEAN THE fil ter");
        let rects = rects_for(&after, from, to);
        assert_eq!(rects.len(), 1, "one line");
        assert!((rects[0].y - 0.18).abs() < 1e-4, "{rects:?}");
    }

    #[test]
    fn a_repeated_quote_prefers_matching_context_then_the_old_place() {
        let before = page(&["A: Filter.", "B: Filter.", "C: Filter."]);
        let b = anchor_words(&before, 3, 4).unwrap();
        assert_eq!(b.quote, "Filter.");
        // Context changed for all; the nearest to the old place wins.
        let after = page(&["X Filter.", "Y Filter.", "Z Filter."]);
        let got = resolve(&after, &b).unwrap();
        assert_eq!(got, (3, 4), "the middle one is nearest");
        // With context intact, context wins over distance.
        let shifted = page(&["intro text that is long", "C: Filter.", "B: Filter."]);
        assert_eq!(texts(&shifted, resolve(&shifted, &b).unwrap()), "Filter.");
        assert_eq!(resolve(&shifted, &b).unwrap(), (8, 9));
    }

    #[test]
    fn a_vanished_quote_is_not_found() {
        let before = page(&["Use 2 tablets"]);
        let a = anchor_words(&before, 1, 3).unwrap();
        let after = page(&["Use one capsule"]);
        assert_eq!(resolve(&after, &a), None);
        assert_eq!(resolve(&[], &a), None);
        assert_eq!(resolve(&after, &TextAnchor::default()), None);
    }

    #[test]
    fn rects_join_words_per_line() {
        let w = page(&["one two three", "four five"]);
        let r = rects_for(&w, 1, 4);
        assert_eq!(r.len(), 2);
        assert!((r[0].x - w[1].x).abs() < 1e-6);
        assert!((r[0].x + r[0].w - (w[2].x + w[2].w)).abs() < 1e-6);
        assert!((r[1].y - w[3].y).abs() < 1e-6);
        assert!(rects_for(&w, 4, 99).len() == 1);
    }

    #[test]
    fn the_nearest_word_to_a_point() {
        let w = page(&["alpha beta", "gamma"]);
        assert_eq!(nearest_word(&w, 0.06, 0.11), Some(0));
        assert_eq!(nearest_word(&w, 0.9, 0.105), Some(1));
        assert_eq!(nearest_word(&w, 0.0, 0.9), Some(2));
        assert_eq!(nearest_word(&[], 0.5, 0.5), None);
    }

    #[test]
    fn non_ascii_text_and_case_folding() {
        let before = page(&["Wasserhärte einstellen: Stufe 3"]);
        let a = anchor_words(&before, 0, 2).unwrap();
        let after = page(&["WASSERHÄRTE EIN STELLEN : Stufe 3"]);
        assert_eq!(resolve(&after, &a), Some((0, 4)));
    }
}
