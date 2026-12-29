//! Snippets with highlight ranges.
//!
//! Tantivy's snippet generator only knows the exact terms of one field, so
//! stem, prefix, fuzzy and code matches would go unmarked. Instead the page
//! text is tokenized again with the index analyzers and every token is
//! classified with the same rules the query used ([`MatchKind`]); the window
//! with the most (weighted) matches becomes the snippet.
//!
//! Highlight ranges are **character offsets** (Unicode scalar values, i.e.
//! what `Array.from(snippet)` indexes in JavaScript), half-open
//! `[start, end)`, into the snippet text as returned (whitespace runs are
//! collapsed to one space; an ellipsis `…` marks cut text).

use std::collections::{HashMap, HashSet};

use manualhive_core::{query_code_key, query_display_code_key};
use serde::Serialize;
use tantivy::tokenizer::TextAnalyzer;

use crate::query::{ParsedQuery, fuzzy_distance};
use crate::schema::{STEM_LANGUAGES, stem_analyzer, stem_index, text_analyzer};

/// How a page token matched the query (best first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    /// An error/status code (canonical key equal).
    Code,
    /// Part of a quoted phrase (or of a split word such as `F-05`).
    Phrase,
    /// The folded word itself.
    Text,
    /// Same stem in the page language.
    Stem,
    /// A household synonym of a query word (folded or stemmed).
    Synonym,
    /// Starts with the last query word.
    Prefix,
    /// Within the fuzzy edit distance.
    Fuzzy,
    /// Found by meaning only (hybrid search): no query word is on
    /// the page. Never produced by the highlighter.
    Semantic,
    /// Found in the page's AI text only: a summary, keywords, a
    /// question or an outline title (see the hit's `ai`). Never produced
    /// by the highlighter.
    Ai,
}

impl MatchKind {
    fn weight(self) -> u32 {
        match self {
            MatchKind::Code => 6,
            MatchKind::Phrase | MatchKind::Text => 4,
            MatchKind::Stem => 3,
            MatchKind::Synonym => 2,
            MatchKind::Prefix | MatchKind::Fuzzy => 1,
            MatchKind::Semantic | MatchKind::Ai => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snippet {
    pub text: String,
    /// `[start, end)` character offsets into `text`.
    pub highlights: Vec<[usize; 2]>,
}

/// The highlighting result for one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageMatch {
    pub snippet: Snippet,
    /// Best match kind found in the whole page, if any.
    pub best: Option<MatchKind>,
}

struct Tok {
    from: usize,
    to: usize,
    text: String,
}

fn tokens(analyzer: &mut TextAnalyzer, text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut ts = analyzer.token_stream(text);
    while ts.advance() {
        let t = ts.token();
        out.push(Tok {
            from: t.offset_from,
            to: t.offset_to,
            text: t.text.clone(),
        });
    }
    out
}

/// Optimal string alignment distance, giving up above `max`.
fn edit_distance(a: &str, b: &str, max: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let w = b.len() + 1;
    let mut d = vec![0usize; (a.len() + 1) * w];
    for (j, cell) in d.iter_mut().enumerate().take(w) {
        *cell = j;
    }
    for i in 1..=a.len() {
        d[i * w] = i;
        let mut row_min = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1)
                .min(d[i * w + j - 1] + 1)
                .min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max {
            return None;
        }
    }
    let v = d[a.len() * w + b.len()];
    (v <= max).then_some(v)
}

/// The query's matching rules, prepared once per search.
pub struct Matcher {
    codes: HashSet<String>,
    exact: HashSet<String>,
    phrases: Vec<Vec<String>>,
    prefix: Option<String>,
    fuzzy: Vec<(String, usize)>,
    /// Raw single-token words (stemmed per page language on demand).
    words: Vec<String>,
    stems: HashMap<usize, HashSet<String>>,
    /// Single-token synonyms (folded) and their raw forms (stemmed per
    /// page language on demand); multi-token synonyms as phrases.
    syn_exact: HashSet<String>,
    syn_words: Vec<String>,
    syn_stems: HashMap<usize, HashSet<String>>,
    syn_phrases: Vec<Vec<String>>,
}

impl Matcher {
    pub fn new(q: &ParsedQuery) -> Matcher {
        let syns = || q.words.iter().flat_map(|w| w.synonyms.iter());
        let mut phrases = q.phrases.clone();
        phrases.extend(q.split_words().cloned());
        Matcher {
            codes: q.codes().into_iter().collect(),
            exact: q.single_tokens().map(|(_, t)| t.to_owned()).collect(),
            phrases,
            prefix: q.prefix.clone(),
            fuzzy: q
                .single_tokens()
                .filter(|(_, t)| !t.chars().any(|c| c.is_ascii_digit()))
                .map(|(_, t)| (t.to_owned(), usize::from(fuzzy_distance(t.chars().count()))))
                .filter(|(_, d)| *d > 0)
                .collect(),
            words: q.single_tokens().map(|(w, _)| w.raw.clone()).collect(),
            stems: HashMap::new(),
            syn_exact: syns()
                .filter(|s| s.tokens.len() == 1)
                .map(|s| s.tokens[0].clone())
                .collect(),
            syn_words: syns()
                .filter(|s| s.tokens.len() == 1)
                .map(|s| s.raw.clone())
                .collect(),
            syn_stems: HashMap::new(),
            syn_phrases: syns()
                .filter(|s| s.tokens.len() > 1)
                .map(|s| s.tokens.clone())
                .collect(),
        }
    }

    fn syn_stems_for(&mut self, lang_index: usize) -> &HashSet<String> {
        let words = &self.syn_words;
        self.syn_stems.entry(lang_index).or_insert_with(|| {
            let mut a = stem_analyzer(STEM_LANGUAGES[lang_index].1);
            words
                .iter()
                .flat_map(|w| tokens(&mut a, w))
                .map(|t| t.text)
                .collect()
        })
    }

    fn stems_for(&mut self, lang_index: usize) -> &HashSet<String> {
        let words = &self.words;
        self.stems.entry(lang_index).or_insert_with(|| {
            let mut a = stem_analyzer(STEM_LANGUAGES[lang_index].1);
            words
                .iter()
                .flat_map(|w| tokens(&mut a, w))
                .map(|t| t.text)
                .collect()
        })
    }

    /// Classifies every token of `text` and cuts a snippet of about
    /// `max_chars` characters around the best matches.
    pub fn page(&mut self, text: &str, lang: Option<&str>, max_chars: usize) -> PageMatch {
        let (marked, best) = self.classify(text, lang);
        PageMatch {
            snippet: cut(text, &marked, max_chars),
            best,
        }
    }

    /// How each of `words` (a page's words in reading order) matches: the
    /// words are joined with spaces and classified like page text, so codes
    /// split over two words (`Err 5`, `F -05`) mark both.
    pub fn words<S: AsRef<str>>(
        &mut self,
        words: &[S],
        lang: Option<&str>,
    ) -> Vec<Option<MatchKind>> {
        let mut text = String::new();
        let mut spans = Vec::with_capacity(words.len());
        for w in words {
            if !text.is_empty() {
                text.push(' ');
            }
            let from = text.len();
            text.push_str(w.as_ref());
            spans.push((from, text.len()));
        }
        let (marked, _) = self.classify(&text, lang);
        spans
            .iter()
            .map(|&(from, to)| {
                marked
                    .iter()
                    .filter(|(a, b, _)| *a < to && *b > from)
                    .map(|m| m.2)
                    .min()
            })
            .collect()
    }

    /// Byte ranges of the matching tokens of `text` (adjacent parts of one
    /// match merged) with their kind, and the best kind.
    fn classify(
        &mut self,
        text: &str,
        lang: Option<&str>,
    ) -> (Vec<(usize, usize, MatchKind)>, Option<MatchKind>) {
        let toks = tokens(&mut text_analyzer(), text);
        let mut kinds: Vec<Option<MatchKind>> = vec![None; toks.len()];
        // Token i is highlighted together with token i + 1 (`F-05`).
        let mut joined = vec![false; toks.len()];
        let mark = |kinds: &mut Vec<Option<MatchKind>>, i: usize, k: MatchKind| {
            if kinds[i].is_none_or(|old| k < old) {
                kinds[i] = Some(k);
            }
        };

        // Codes: single tokens and adjacent pairs (`F-05`, `Err 5`, `E 24`).
        if !self.codes.is_empty() {
            for i in 0..toks.len() {
                let tok = &text[toks[i].from..toks[i].to];
                if query_code_key(tok)
                    .or_else(|| query_display_code_key(tok))
                    .is_some_and(|k| self.codes.contains(&k))
                {
                    mark(&mut kinds, i, MatchKind::Code);
                }
                if let Some(next) = toks.get(i + 1)
                    && next.from - toks[i].to <= 2
                    && query_code_key(&text[toks[i].from..next.to])
                        .is_some_and(|k| self.codes.contains(&k))
                {
                    mark(&mut kinds, i, MatchKind::Code);
                    mark(&mut kinds, i + 1, MatchKind::Code);
                    joined[i] = true;
                }
            }
        }
        let phrases = self
            .phrases
            .iter()
            .map(|p| (p, MatchKind::Phrase))
            .chain(self.syn_phrases.iter().map(|p| (p, MatchKind::Synonym)));
        for (p, kind) in phrases {
            if p.is_empty() || p.len() > toks.len() {
                continue;
            }
            for start in 0..=toks.len() - p.len() {
                if toks[start..start + p.len()]
                    .iter()
                    .zip(p)
                    .all(|(t, w)| t.text == *w)
                {
                    for i in start..start + p.len() {
                        mark(&mut kinds, i, kind);
                        if i + 1 < start + p.len() && toks[i + 1].from - toks[i].to <= 1 {
                            // Split words (`F-05`, `wi-fi`) stay one range.
                            joined[i] = true;
                        }
                    }
                }
            }
        }
        let stem_lang = lang.and_then(stem_index);
        let any_words = !self.words.is_empty() || !self.syn_words.is_empty();
        let stem_map: HashMap<usize, String> = match stem_lang {
            Some(li) if any_words => tokens(&mut stem_analyzer(STEM_LANGUAGES[li].1), text)
                .into_iter()
                .map(|t| (t.from, t.text))
                .collect(),
            _ => HashMap::new(),
        };
        let stems = match stem_lang {
            Some(li) if !self.words.is_empty() => Some(self.stems_for(li).clone()),
            _ => None,
        };
        let syn_stems = match stem_lang {
            Some(li) if !self.syn_words.is_empty() => Some(self.syn_stems_for(li).clone()),
            _ => None,
        };
        for (i, t) in toks.iter().enumerate() {
            if self.exact.contains(&t.text) {
                mark(&mut kinds, i, MatchKind::Text);
                continue;
            }
            if let Some(stems) = &stems
                && stem_map.get(&t.from).is_some_and(|s| stems.contains(s))
            {
                mark(&mut kinds, i, MatchKind::Stem);
                continue;
            }
            if self.syn_exact.contains(&t.text)
                || syn_stems
                    .as_ref()
                    .is_some_and(|s| stem_map.get(&t.from).is_some_and(|x| s.contains(x)))
            {
                mark(&mut kinds, i, MatchKind::Synonym);
                continue;
            }
            if self
                .prefix
                .as_ref()
                .is_some_and(|p| t.text.starts_with(p.as_str()))
            {
                mark(&mut kinds, i, MatchKind::Prefix);
                continue;
            }
            if self
                .fuzzy
                .iter()
                .any(|(w, d)| edit_distance(&t.text, w, *d).is_some())
            {
                mark(&mut kinds, i, MatchKind::Fuzzy);
            }
        }

        let best = kinds.iter().flatten().min().copied();
        let mut marked: Vec<(usize, usize, MatchKind)> = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            if let Some(mut k) = kinds[i] {
                let from = toks[i].from;
                while joined[i] && i + 1 < toks.len() && kinds[i + 1].is_some() {
                    i += 1;
                    k = k.min(kinds[i].unwrap_or(k));
                }
                marked.push((from, toks[i].to, k));
            }
            i += 1;
        }
        (marked, best)
    }
}

/// Byte offset `chars` characters after `from` (or the end).
fn advance_chars(text: &str, from: usize, chars: usize) -> usize {
    text[from..]
        .char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| from + i)
}

/// Byte offset `chars` characters before `to` (or 0).
fn back_chars(text: &str, to: usize, chars: usize) -> usize {
    if chars == 0 {
        return to;
    }
    text[..to]
        .char_indices()
        .rev()
        .nth(chars - 1)
        .map_or(0, |(i, _)| i)
}

/// Chooses the window and renders it.
fn cut(text: &str, marked: &[(usize, usize, MatchKind)], max_chars: usize) -> Snippet {
    let max_chars = max_chars.max(20);
    // Window start: the marked token that begins the heaviest window
    // (prefix sums over the weights; window ends only move forward).
    let mut sums = Vec::with_capacity(marked.len() + 1);
    sums.push(0u32);
    for m in marked {
        sums.push(sums.last().copied().unwrap_or(0) + m.2.weight());
    }
    let (mut best_start, mut best_score, mut j) = (0usize, 0u32, 0usize);
    for (i, m) in marked.iter().enumerate() {
        let limit = advance_chars(text, m.0, max_chars);
        j = j.max(i);
        while j < marked.len() && marked[j].1 <= limit {
            j += 1;
        }
        let score = sums[j] - sums[i];
        if score > best_score {
            best_score = score;
            best_start = m.0;
        }
    }
    // Some context before the first match, at a word start.
    let mut begin = back_chars(text, best_start, max_chars / 5);
    if begin > 0 {
        begin = text[begin..best_start]
            .find(char::is_whitespace)
            .map_or(begin, |i| begin + i);
    }
    let mut end = advance_chars(text, begin, max_chars);
    if end < text.len()
        && let Some(i) = text[begin..end].rfind(char::is_whitespace)
        && i > (end - begin) / 2
    {
        end = begin + i;
    }
    render(text, begin, end, marked)
}

fn render(text: &str, begin: usize, end: usize, marked: &[(usize, usize, MatchKind)]) -> Snippet {
    let mut out = String::new();
    let mut n = 0usize;
    // (byte offset in text, char offset in out) at every char boundary.
    let mut map: Vec<(usize, usize)> = Vec::new();
    let mut last_ws = true;
    if begin > 0 {
        out.push('…');
        out.push(' ');
        n = 2;
    }
    for (bi, c) in text[begin..end].char_indices() {
        map.push((begin + bi, n));
        if c.is_whitespace() {
            if !last_ws {
                out.push(' ');
                n += 1;
            }
            last_ws = true;
        } else {
            out.push(c);
            n += 1;
            last_ws = false;
        }
    }
    map.push((end, n));
    if out.ends_with(' ') {
        out.pop();
        n -= 1;
    }
    if end < text.len() {
        out.push_str(" …");
    }
    let at = |b: usize| -> usize {
        match map.binary_search_by_key(&b, |(x, _)| *x) {
            Ok(i) => map[i].1.min(n),
            Err(i) => map.get(i).map_or(n, |m| m.1.min(n)),
        }
    };
    let highlights = marked
        .iter()
        .filter(|(from, to, _)| *from >= begin && *to <= end)
        .map(|(from, to, _)| [at(*from), at(*to)])
        .filter(|[a, b]| a < b)
        .collect();
    Snippet {
        text: out,
        highlights,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hl(s: &Snippet) -> Vec<String> {
        let chars: Vec<char> = s.text.chars().collect();
        s.highlights
            .iter()
            .map(|[a, b]| chars[*a..*b].iter().collect())
            .collect()
    }

    #[test]
    fn word_boxes_match_like_text() {
        let words = ["Fehler", "FOS:", "Pumpe", "Err", "5", "entkalken", "E24."];
        let q = ParsedQuery::parse("F05");
        assert_eq!(
            Matcher::new(&q).words(&words, Some("de")),
            [None, Some(MatchKind::Code), None, None, None, None, None]
        );
        let q = ParsedQuery::parse("err5 e24 entkalkung");
        assert_eq!(
            Matcher::new(&q).words(&words, Some("de")),
            [
                None,
                None,
                None,
                Some(MatchKind::Code),
                Some(MatchKind::Code),
                Some(MatchKind::Stem),
                Some(MatchKind::Code)
            ]
        );
        assert_eq!(
            crate::match_words("", &words, None, &Default::default()),
            vec![None; words.len()]
        );
        assert!(crate::match_words("x", &[] as &[&str], None, &Default::default()).is_empty());
    }

    #[test]
    fn distances() {
        assert_eq!(edit_distance("filtr", "filter", 1), Some(1));
        assert_eq!(edit_distance("deskale", "descale", 1), Some(1));
        assert_eq!(edit_distance("ab", "ba", 1), Some(1));
        assert_eq!(edit_distance("abc", "xyz", 2), None);
    }

    #[test]
    fn highlights_every_kind() {
        let q = ParsedQuery::parse("E24 entkalken filtr \"drain pump\" desc");
        let mut m = Matcher::new(&q);
        let text = "Fehler E24: die  Entkalkung starten.\nFilter prüfen, drain pump, descale";
        let pm = m.page(text, Some("de"), 400);
        assert_eq!(pm.best, Some(MatchKind::Code));
        assert_eq!(
            hl(&pm.snippet),
            ["E24", "Entkalkung", "Filter", "drain pump", "descale"]
        );
        assert!(!pm.snippet.text.contains("  "));

        // Codes written with a separator, in a long text: the window moves.
        let q = ParsedQuery::parse("F05");
        let mut m = Matcher::new(&q);
        let text = format!(
            "{} Störung F-05 Pumpe {}",
            "Wort ".repeat(100),
            "Ende ".repeat(100)
        );
        let pm = m.page(&text, Some("de"), 80);
        assert_eq!(hl(&pm.snippet), ["F-05"]);
        assert!(pm.snippet.text.starts_with('…') && pm.snippet.text.ends_with('…'));
        assert!(pm.snippet.text.chars().count() <= 90);

        // No match: the start of the page.
        let pm = m.page("Nothing here. ", None, 80);
        assert_eq!(pm.best, None);
        assert_eq!(pm.snippet.text, "Nothing here.");
        assert!(pm.snippet.highlights.is_empty());

        // Non-ASCII offsets are characters.
        let q = ParsedQuery::parse("detartrer");
        let pm = Matcher::new(&q).page("Ça: détartrer", Some("fr"), 80);
        assert_eq!(pm.snippet.highlights, vec![[4, 13]]);
        assert_eq!(hl(&pm.snippet), ["détartrer"]);
    }
}
