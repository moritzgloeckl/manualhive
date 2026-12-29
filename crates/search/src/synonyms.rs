//! Household synonym groups, prepared for query expansion.
//!
//! A query word belongs to a group when it equals one of the group's terms
//! after the text analyzer (lowercase, ASCII folding) or has the same stem
//! as a term in one of the stemmed languages (`descaling` → `descale`). Its
//! expansions are the group's other terms; search looks for them in the
//! text and in every stemmed field at a lower weight than the word itself
//! (see [`crate::query`]), and the highlighter marks them as
//! [`MatchKind::Synonym`](crate::MatchKind::Synonym).
//!
//! Code-shaped words are never expanded (and code-shaped terms are never
//! used): `E24` must not find anything but `E24`.

use manualhive_core::query_code_key;
use tantivy::tokenizer::TextAnalyzer;

use crate::schema::{STEM_LANGUAGES, stem_analyzer, text_analyzer};

/// Shortest stem that counts for group membership (very short stems of
/// foreign words collide too easily).
const MIN_STEM_CHARS: usize = 3;

/// One term of a group, analyzed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynonymTerm {
    /// As stored.
    pub raw: String,
    /// Text-analyzer tokens (several for `lave-vaisselle`, `drain pump`).
    pub tokens: Vec<String>,
    /// For a single-token term: its stem per [`STEM_LANGUAGES`] entry.
    stems: Vec<Option<String>>,
}

/// The household's synonym groups, analyzed once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Synonyms {
    /// The groups as loaded (to tell whether a cached copy is current).
    source: Vec<Vec<String>>,
    groups: Vec<Vec<SynonymTerm>>,
}

fn analyze(a: &mut TextAnalyzer, s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ts = a.token_stream(s);
    while ts.advance() {
        out.push(ts.token().text.clone());
    }
    out
}

/// The stem of a single-token word in every stemmed language.
fn stems_of(stemmers: &mut [TextAnalyzer], raw: &str) -> Vec<Option<String>> {
    stemmers
        .iter_mut()
        .map(|s| match analyze(s, raw).as_slice() {
            [one] if one.chars().count() >= MIN_STEM_CHARS => Some(one.clone()),
            _ => None,
        })
        .collect()
}

fn stemmers() -> Vec<TextAnalyzer> {
    STEM_LANGUAGES
        .iter()
        .map(|(_, l)| stem_analyzer(*l))
        .collect()
}

impl Synonyms {
    pub fn new(groups: Vec<Vec<String>>) -> Synonyms {
        let mut text = text_analyzer();
        let mut stemmers = stemmers();
        let prepared = groups
            .iter()
            .map(|g| {
                g.iter()
                    .filter(|t| !t.split_whitespace().any(|w| query_code_key(w).is_some()))
                    .filter_map(|raw| {
                        let tokens = analyze(&mut text, raw);
                        let stems = if tokens.len() == 1 {
                            stems_of(&mut stemmers, raw)
                        } else {
                            Vec::new()
                        };
                        (!tokens.is_empty()).then(|| SynonymTerm {
                            raw: raw.clone(),
                            tokens,
                            stems,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|g| g.len() >= 2)
            .collect();
        Synonyms {
            source: groups,
            groups: prepared,
        }
    }

    /// Whether this was built from exactly `groups`.
    pub fn is_for(&self, groups: &[Vec<String>]) -> bool {
        self.source == groups
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The terms a query word expands to: the other terms of every group the
    /// word belongs to (none for code-shaped words or words with digits).
    /// `tokens` are the word's text-analyzer tokens.
    pub fn expand(&self, raw: &str, tokens: &[String]) -> Vec<SynonymTerm> {
        if self.groups.is_empty()
            || query_code_key(raw).is_some()
            || raw.chars().any(|c| c.is_ascii_digit())
        {
            return Vec::new();
        }
        let [token] = tokens else {
            return Vec::new();
        };
        let word_stems = stems_of(&mut stemmers(), raw);
        let mut out: Vec<SynonymTerm> = Vec::new();
        for group in &self.groups {
            let member = group.iter().any(|t| {
                t.tokens.as_slice() == [token.clone()]
                    || t.stems
                        .iter()
                        .zip(&word_stems)
                        .any(|(a, b)| a.is_some() && a == b)
            });
            if !member {
                continue;
            }
            for t in group {
                let same = t.tokens.as_slice() == [token.clone()];
                if !same && !out.iter().any(|o| o.tokens == t.tokens) {
                    out.push(t.clone());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(g: &[&[&str]]) -> Synonyms {
        Synonyms::new(
            g.iter()
                .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
                .collect(),
        )
    }

    fn raws(v: Vec<SynonymTerm>) -> Vec<String> {
        v.into_iter().map(|t| t.raw).collect()
    }

    #[test]
    fn membership_by_word_or_stem() {
        let s = groups(&[
            &["descale", "entkalken", "détartrer"],
            &["dishwasher", "lave-vaisselle"],
            &["error", "E24"],
        ]);
        let tok = |w: &str| vec![w.to_lowercase()];
        assert_eq!(
            raws(s.expand("Descale", &tok("descale"))),
            ["entkalken", "détartrer"]
        );
        // Same stem (English): descaling → descale.
        assert_eq!(
            raws(s.expand("descaling", &tok("descaling"))),
            ["descale", "entkalken", "détartrer"]
        );
        assert_eq!(
            raws(s.expand("Entkalkung", &tok("entkalkung"))),
            ["descale", "entkalken", "détartrer"]
        );
        let multi = s.expand("dishwasher", &tok("dishwasher"));
        assert_eq!(multi[0].tokens, ["lave", "vaisselle"]);
        // Codes never expand, and a code-shaped term is dropped (its group
        // then has a single term and is ignored).
        assert!(s.expand("E24", &tok("e24")).is_empty());
        assert!(s.expand("error", &tok("error")).is_empty());
        assert!(s.expand("pump", &tok("pump")).is_empty());
        assert!(
            Synonyms::default()
                .expand("descale", &tok("descale"))
                .is_empty()
        );
        assert!(s.is_for(&s.source));
    }
}
