//! From the user's query string to a Tantivy query (and the matching rules
//! the snippet highlighter re-applies to the page text).
//!
//! * The query is split on whitespace; `"double quotes"` make a phrase that a
//!   page must contain (an unterminated quote runs to the end).
//! * Every word is searched as alternatives, best of them counts
//!   (dis-max): the canonical **code** key ([`query_code_key`]) as an exact
//!   term of the `codes` field (highest boost; never prefix or fuzzy, so `E2`
//!   does not match `E24` there), the folded word in `text`, its stem in every
//!   `text_<lang>` field, the **last** word as a **prefix** (search as you
//!   type; not when the query ends with a space, and not at first for a
//!   code-shaped word, so `E2` finds neither `E24` nor `E20`: only when that
//!   exact search finds nothing does [`ParsedQuery::code_prefix_fallback`]
//!   retry it as a prefix, so a partial model number `SMV4` still finds
//!   `SMV4H`) and a **fuzzy** match
//!   (Damerau–Levenshtein distance 1 from 4 characters, 2 from 8; never for
//!   words with digits) with low boosts. A word the text analyzer splits
//!   (`F-05`, `Wi-Fi`) is searched as a phrase in `text`.
//! * Adjacent word pairs whose first word is letters only or a code and
//!   whose second has a digit (`Err 5`, `E 24`, `F5 E1`) are also tried as
//!   one code, so a two-part code typed with a space finds it printed
//!   without one (and the reverse: `F5E1` is one code word). After a code
//!   the second word must start with a letter (`E1 2` is not `E12`), and two
//!   codes inside a longer list of codes are not paired (`E1 F2 E3`).
//! * A short word written like a display code (`dE`, `LE`, `4C`, `L`; see
//!   [`query_display_code_key`]) is also searched as that code in `codes`,
//!   scoring a constant [`DISPLAY_CODE_SCORE`], so the page whose
//!   error-code table lists `dE` ranks above pages where "de" is a word;
//!   written as a word (`de`, `Le`) it is not.
//! * A word that belongs to a household synonym group
//!   ([`crate::synonyms`]) also matches the group's other terms (folded in
//!   `text`, stemmed in every `text_<lang>` field, a multi-word term as a
//!   phrase) at [`SYNONYM_BOOST`], well below the word itself, so a page
//!   with the literal word ranks first. Code-shaped words never expand.
//! * Every word (and phrase) is also searched in the page's **AI text**
//!   (summaries, keywords, questions, outline titles; folded, stemmed
//!   in the AI text's own language, and the last word as a prefix) at
//!   [`AI_WEIGHT`] times the boost it gets in the page text, so the
//!   manual's own words always rank first. Codes are never searched there,
//!   and a code-shaped word skips the AI text altogether, so a code query
//!   (`E24`) ranks the same with or without AI text. [`ParsedQuery::build`]
//!   can leave the AI text out (the home network's guests).
//! * Words are OR-ed (BM25 ranks pages with more of them first); phrases are
//!   required. A device filter is a required, zero-scored clause.

use manualhive_core::{query_code_key, query_display_code_key};
use tantivy::Term;
use tantivy::query::{
    BooleanQuery, BoostQuery, ConstScoreQuery, DisjunctionMaxQuery, EmptyQuery, FuzzyTermQuery,
    Occur, PhraseQuery, Query, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::tokenizer::TextAnalyzer;

use crate::schema::{Fields, STEM_LANGUAGES, stem_analyzer, text_analyzer};
use crate::synonyms::{SynonymTerm, Synonyms};

/// Longest accepted query in bytes; longer input is cut (the API refuses it).
pub const MAX_QUERY_LEN: usize = 256;
/// Most words (and phrases) used from one query.
pub const MAX_WORDS: usize = 16;

pub const CODE_BOOST: f32 = 8.0;
/// Score of a page that carries a display code written like one (`dE`,
/// `LE`, `L`): above any single word's BM25 score in the text, so the page
/// whose error-code table lists it ranks before pages with the word.
pub const DISPLAY_CODE_SCORE: f32 = 4.0 * CODE_BOOST;
/// A code of two adjacent words (`Err 5`, `F5 E1`).
pub const PAIR_CODE_BOOST: f32 = 2.0 * CODE_BOOST;
pub const EXACT_BOOST: f32 = 2.0;
pub const STEM_BOOST: f32 = 1.2;
/// Household synonyms (folded or stemmed): a quarter of the literal word.
pub const SYNONYM_BOOST: f32 = 0.5;
/// Prefix and fuzzy matches score a constant (their boost), below a typical
/// BM25 exact match.
pub const PREFIX_BOOST: f32 = 0.6;
pub const FUZZY_BOOST: f32 = 0.4;
const TIE_BREAKER: f32 = 0.1;
/// AI text counts this much of the page text.
pub const AI_WEIGHT: f32 = 0.4;
/// Shortest last word searched as a prefix.
const MIN_PREFIX_CHARS: usize = 2;

/// Allowed edit distance for a fuzzy word of this many characters.
pub fn fuzzy_distance(chars: usize) -> u8 {
    match chars {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// One whitespace-separated word of the query.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    /// As typed (punctuation included).
    pub raw: String,
    /// Tokens of the text analyzer (lowercase, folded).
    pub tokens: Vec<String>,
    /// Canonical code key, if the word looks like a code.
    pub code: Option<String>,
    /// Display-code key (`dE` → `DE`, `4C`, `L`) of a short word written
    /// like a display code ([`query_display_code_key`]): searched as a code
    /// too, while the word keeps its other alternatives.
    pub display_code: Option<String>,
    /// Household synonyms the word expands to.
    pub synonyms: Vec<SynonymTerm>,
}

/// A parsed query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedQuery {
    pub words: Vec<Word>,
    /// Required phrases, as text-analyzer tokens.
    pub phrases: Vec<Vec<String>>,
    /// Code keys of adjacent word pairs (`Err 5`).
    pub pair_codes: Vec<String>,
    /// The folded last word, searched as a prefix.
    pub prefix: Option<String>,
    /// The folded last word when it is code-shaped and would otherwise be
    /// the prefix: searched as a prefix only by the retry after an exact
    /// search found nothing ([`ParsedQuery::code_prefix_fallback`]).
    pub code_prefix: Option<String>,
}

fn analyze(analyzer: &mut TextAnalyzer, s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ts = analyzer.token_stream(s);
    while ts.advance() {
        out.push(ts.token().text.clone());
    }
    out
}

impl ParsedQuery {
    pub fn parse(q: &str) -> ParsedQuery {
        Self::parse_with(q, &Synonyms::default())
    }

    /// [`parse`](Self::parse), expanding words with household synonyms.
    pub fn parse_with(q: &str, synonyms: &Synonyms) -> ParsedQuery {
        let q = truncate(q, MAX_QUERY_LEN);
        let mut analyzer = text_analyzer();
        let mut words: Vec<String> = Vec::new();
        let mut phrases: Vec<Vec<String>> = Vec::new();
        for (i, part) in q.split('"').enumerate() {
            if i % 2 == 1 {
                let tokens = analyze(&mut analyzer, part);
                if !tokens.is_empty() && phrases.len() < MAX_WORDS {
                    phrases.push(tokens);
                }
            } else {
                words.extend(part.split_whitespace().map(str::to_owned));
            }
        }
        words.truncate(MAX_WORDS);
        let words: Vec<Word> = words
            .into_iter()
            .map(|raw| {
                let tokens = analyze(&mut analyzer, &raw);
                let code = query_code_key(&raw);
                let display_code = query_display_code_key(&raw);
                let synonyms = if code.is_none() {
                    synonyms.expand(&raw, &tokens)
                } else {
                    Vec::new()
                };
                Word {
                    tokens,
                    code,
                    display_code,
                    synonyms,
                    raw,
                }
            })
            .filter(|w| !w.tokens.is_empty() || w.code.is_some())
            .collect();
        let mut pair_codes = Vec::new();
        for (i, pair) in words.windows(2).enumerate() {
            let (a, b) = (&pair[0], &pair[1]);
            // `Err 5`, `E 24`; and two codes that make one two-part code
            // (`F5 E1`, printed `F5E1` too). A code is only paired with a
            // word that starts with a letter (`E1 2` is not `E12`), and not
            // inside a list of codes (`E1 F2 E3` is not `E1F2` or `F2E3`).
            let two_codes = a.code.is_some()
                && b.raw.starts_with(|c: char| c.is_ascii_alphabetic())
                && !(i > 0 && words[i - 1].code.is_some())
                && !words.get(i + 2).is_some_and(|w| w.code.is_some());
            let letters = a.raw.chars().all(|c| c.is_alphabetic()) || two_codes;
            if letters
                && b.raw.chars().any(|c| c.is_ascii_digit())
                && let Some(key) = query_code_key(&format!("{} {}", a.raw, b.raw))
                && !pair_codes.contains(&key)
            {
                pair_codes.push(key);
            }
        }
        // Search as you type: the last word is a prefix unless the user
        // finished it with a space or it sits inside a closed phrase. A
        // code-shaped word is not a prefix at first: `E2` must not find (or
        // highlight) `E24` and `E20` through the text field either.
        let ends_open = !q.ends_with(char::is_whitespace) && !q.ends_with('"');
        let open_last = words
            .last()
            .filter(|_| ends_open)
            .filter(|w| w.tokens.len() == 1)
            .filter(|w| w.tokens[0].chars().count() >= MIN_PREFIX_CHARS);
        let prefix = open_last
            .filter(|w| w.code.is_none())
            .map(|w| w.tokens[0].clone());
        let code_prefix = open_last
            .filter(|w| w.code.is_some())
            .map(|w| w.tokens[0].clone());
        ParsedQuery {
            words,
            phrases,
            pair_codes,
            prefix,
            code_prefix,
        }
    }

    /// The query to retry when this one found nothing and its last word is
    /// code-shaped: the same query with that word also searched as a prefix
    /// (`SMV4` → `SMV4H`, `WWD32` → `WWD320`). Never used while the exact
    /// query has hits, so an existing `E2` is never joined by `E24`.
    pub fn code_prefix_fallback(&self) -> Option<ParsedQuery> {
        let prefix = self.code_prefix.clone()?;
        Some(ParsedQuery {
            prefix: Some(prefix),
            code_prefix: None,
            ..self.clone()
        })
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.phrases.is_empty() && self.pair_codes.is_empty()
    }

    /// Every code key the query searches for.
    pub fn codes(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .words
            .iter()
            .filter_map(|w| w.code.clone().or_else(|| w.display_code.clone()))
            .collect();
        out.extend(self.pair_codes.iter().cloned());
        out.sort();
        out.dedup();
        out
    }

    /// Single-token words (searched exactly, stemmed and fuzzy).
    pub fn single_tokens(&self) -> impl Iterator<Item = (&Word, &str)> {
        self.words
            .iter()
            .filter(|w| w.tokens.len() == 1)
            .map(|w| (w, w.tokens[0].as_str()))
    }

    /// Words the analyzer splits, matched as phrases.
    pub fn split_words(&self) -> impl Iterator<Item = &Vec<String>> {
        self.words
            .iter()
            .filter(|w| w.tokens.len() > 1)
            .map(|w| &w.tokens)
    }

    /// The Tantivy query, optionally limited to one device and/or one
    /// document; with `ai`, the AI text is searched too, and with `review`
    /// also the AI text no reader may see yet (editors only).
    pub fn build(
        &self,
        fields: &Fields,
        device: Option<i64>,
        document: Option<i64>,
        ai: bool,
        review: bool,
    ) -> Box<dyn Query> {
        if self.is_empty() {
            return Box::new(EmptyQuery);
        }
        // The AI text fields searched (with their stems).
        let mut ai_sets: Vec<(Field, &[Field])> = Vec::new();
        if ai {
            ai_sets.push((fields.ai, &fields.ai_stems));
            if review {
                ai_sets.push((fields.air, &fields.air_stems));
            }
        }
        let mut stemmers: Vec<TextAnalyzer> = STEM_LANGUAGES
            .iter()
            .map(|(_, l)| stem_analyzer(*l))
            .collect();
        let mut should: Vec<Box<dyn Query>> = Vec::new();
        let last = self.words.len().saturating_sub(1);
        for (idx, word) in self.words.iter().enumerate() {
            let mut alts: Vec<Box<dyn Query>> = Vec::new();
            // A code-shaped word never searches the AI text, so how a code
            // (`E24`) ranks does not depend on what an AI wrote.
            let ai = ai && word.code.is_none();
            if let Some(code) = &word.code {
                alts.push(boost(term(fields.codes, code), CODE_BOOST));
            } else if let Some(code) = &word.display_code {
                // A constant: BM25 on the `codes` field favours pages with
                // few codes, and a table of display codes has many, while
                // "de"/"le" are frequent words elsewhere.
                alts.push(Box::new(ConstScoreQuery::new(
                    term(fields.codes, code),
                    DISPLAY_CODE_SCORE,
                )));
            }
            match word.tokens.as_slice() {
                [] => {}
                [t] => {
                    alts.push(boost(term(fields.text, t), EXACT_BOOST));
                    let mut seen: Vec<(usize, String)> = Vec::new();
                    for (i, stemmer) in stemmers.iter_mut().enumerate() {
                        if let [s] = analyze(stemmer, &word.raw).as_slice() {
                            seen.push((i, s.clone()));
                        }
                    }
                    if ai {
                        for &(field, stems) in &ai_sets {
                            alts.push(boost(term(field, t), EXACT_BOOST * AI_WEIGHT));
                            for (i, s) in &seen {
                                alts.push(boost(term(stems[*i], s), STEM_BOOST * AI_WEIGHT));
                            }
                        }
                    }
                    for (i, s) in seen {
                        alts.push(boost(term(fields.stems[i], &s), STEM_BOOST));
                    }
                    if idx == last && self.prefix.as_deref() == Some(t.as_str()) {
                        let q = FuzzyTermQuery::new_prefix(
                            Term::from_field_text(fields.text, t),
                            0,
                            true,
                        );
                        alts.push(boost(Box::new(q), PREFIX_BOOST));
                        if ai {
                            for &(field, _) in &ai_sets {
                                let q = FuzzyTermQuery::new_prefix(
                                    Term::from_field_text(field, t),
                                    0,
                                    true,
                                );
                                alts.push(boost(Box::new(q), PREFIX_BOOST * AI_WEIGHT));
                            }
                        }
                    }
                    let d = fuzzy_distance(t.chars().count());
                    if d > 0 && !t.chars().any(|c| c.is_ascii_digit()) {
                        let q = FuzzyTermQuery::new(Term::from_field_text(fields.text, t), d, true);
                        alts.push(boost(Box::new(q), FUZZY_BOOST));
                    }
                }
                tokens => {
                    alts.push(boost(phrase(fields, tokens), EXACT_BOOST));
                    if ai {
                        for &(field, _) in &ai_sets {
                            alts.push(boost(phrase_in(field, tokens), EXACT_BOOST * AI_WEIGHT));
                        }
                    }
                }
            }
            for syn in &word.synonyms {
                match syn.tokens.as_slice() {
                    [t] => {
                        alts.push(boost(term(fields.text, t), SYNONYM_BOOST));
                        for (i, stemmer) in stemmers.iter_mut().enumerate() {
                            if let [s] = analyze(stemmer, &syn.raw).as_slice() {
                                alts.push(boost(term(fields.stems[i], s), SYNONYM_BOOST));
                            }
                        }
                    }
                    tokens => alts.push(boost(phrase(fields, tokens), SYNONYM_BOOST)),
                }
            }
            if !alts.is_empty() {
                should.push(Box::new(DisjunctionMaxQuery::with_tie_breaker(
                    alts,
                    TIE_BREAKER,
                )));
            }
        }
        // A code made of two typed words outranks a page that has only one
        // of them as a code (`H7 E2` finds `H7E2` before a page with `E2`).
        for code in &self.pair_codes {
            should.push(boost(term(fields.codes, code), PAIR_CODE_BOOST));
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = self
            .phrases
            .iter()
            .map(|p| {
                let q = boost(phrase(fields, p), EXACT_BOOST);
                if !ai {
                    return (Occur::Must, q);
                }
                // In the page text or, ranked lower, in its AI text.
                let mut alts = vec![q];
                for &(field, _) in &ai_sets {
                    alts.push(boost(phrase_in(field, p), EXACT_BOOST * AI_WEIGHT));
                }
                let either: Box<dyn Query> =
                    Box::new(DisjunctionMaxQuery::with_tie_breaker(alts, TIE_BREAKER));
                (Occur::Must, either)
            })
            .collect();
        if !should.is_empty() {
            let words: Box<dyn Query> = Box::new(BooleanQuery::union(should));
            // With a required phrase the words only rank; otherwise one of
            // them must match.
            let occur = if clauses.is_empty() {
                Occur::Must
            } else {
                Occur::Should
            };
            clauses.push((occur, words));
        }
        if let Some(dev) = device {
            let filter = TermQuery::new(fields.device_term(dev), IndexRecordOption::Basic);
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(Box::new(filter), 0.0)),
            ));
        }
        if let Some(doc) = document {
            let filter = TermQuery::new(fields.doc_term(doc), IndexRecordOption::Basic);
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(Box::new(filter), 0.0)),
            ));
        }
        Box::new(BooleanQuery::new(clauses))
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn term(field: tantivy::schema::Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, text),
        IndexRecordOption::WithFreqs,
    ))
}

fn phrase(fields: &Fields, tokens: &[String]) -> Box<dyn Query> {
    phrase_in(fields.text, tokens)
}

fn phrase_in(field: tantivy::schema::Field, tokens: &[String]) -> Box<dyn Query> {
    match tokens {
        [t] => term(field, t),
        _ => Box::new(PhraseQuery::new(
            tokens
                .iter()
                .map(|t| Term::from_field_text(field, t))
                .collect(),
        )),
    }
}

fn boost(q: Box<dyn Query>, b: f32) -> Box<dyn Query> {
    Box::new(BoostQuery::new(q, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let q = ParsedQuery::parse("Err 5 \"drain pump\" FOS desc");
        let raws: Vec<&str> = q.words.iter().map(|w| w.raw.as_str()).collect();
        assert_eq!(raws, ["Err", "5", "FOS", "desc"]);
        assert_eq!(
            q.phrases,
            vec![vec!["drain".to_string(), "pump".to_string()]]
        );
        assert_eq!(q.pair_codes, ["ERR5"]);
        assert_eq!(q.words[2].code.as_deref(), Some("F5"));
        assert_eq!(q.prefix.as_deref(), Some("desc"));
        assert_eq!(q.codes(), ["ERR5", "F5"]);

        assert_eq!(ParsedQuery::parse("desc ").prefix, None);
        // Codes are exact: no prefix (E2 is not E24), plain words still are.
        assert_eq!(ParsedQuery::parse("E2").prefix, None);
        assert_eq!(ParsedQuery::parse("Error E2").prefix, None);
        assert_eq!(
            ParsedQuery::parse("E2 desc").prefix.as_deref(),
            Some("desc")
        );
        assert_eq!(ParsedQuery::parse("E 24").pair_codes, ["E24"]);
        assert_eq!(ParsedQuery::parse("F5 E1").pair_codes, ["F5E1"]);
        // A code and a number are not one code; a list of codes is no pair.
        assert!(ParsedQuery::parse("E1 2").pair_codes.is_empty());
        assert_eq!(ParsedQuery::parse("E1 2").codes(), ["E1"]);
        assert!(ParsedQuery::parse("E1 F2 E3").pair_codes.is_empty());
        assert_eq!(ParsedQuery::parse("pump F5 E1 noise").pair_codes, ["F5E1"]);
        assert_eq!(ParsedQuery::parse("F-05").words[0].tokens, ["f", "05"]);
        assert_eq!(ParsedQuery::parse("F-05").codes(), ["F5"]);
        assert!(ParsedQuery::parse(" ?! ").is_empty());
        assert_eq!(ParsedQuery::parse("\"open phrase").phrases.len(), 1);
        let long = "wort ".repeat(100);
        assert_eq!(ParsedQuery::parse(&long).words.len(), MAX_WORDS);
        assert_eq!(fuzzy_distance(4), 1);
        assert_eq!(fuzzy_distance(8), 2);
        assert_eq!(fuzzy_distance(3), 0);
        // Multi-byte input is cut on a character boundary.
        let wide = "é".repeat(MAX_QUERY_LEN);
        assert_eq!(truncate(&wide, 255).len(), 254);
        assert_eq!(truncate("abc", 255), "abc");
    }
}
