//! Index schema, analyzers and the page → document mapping.
//!
//! One Tantivy document per page:
//!
//! | Field | Kind | Content |
//! |---|---|---|
//! | `key` | raw string | `"<document>:<page>"`, the unique key used to replace a page |
//! | `doc`, `page`, `space` | u64, indexed + fast + stored | identity and scoping |
//! | `device` | u64, indexed + fast + stored, multi-valued | devices the document is linked to |
//! | `lang` | raw string, stored | page language (ISO 639-1) |
//! | `codes` | raw string, stored, multi-valued | canonical code keys (`manualhive_core::normalize_code`), plus [`ocr_confusable_codes`] on OCR'd pages |
//! | `text` | [`TEXT_TOKENIZER`] with positions, stored | the page text, lowercased and ASCII-folded |
//! | `text_<lang>` | [`stem_tokenizer_name`] | the page text stemmed in the page language (only that one field is filled) |
//! | `ai` | [`TEXT_TOKENIZER`] with positions, stored, multi-valued | the page's AI text: summaries, keywords, questions and outline titles, one value each |
//! | `ai_kind` | raw string, stored, multi-valued | parallel to `ai`: `<kind>:<lang>` of each value, `<kind>:<lang>:<figure id>` for figure and photo descriptions |
//! | `ai_<lang>` | [`stem_tokenizer_name`] | the AI text stemmed in its own language |
//! | `air`, `air_kind`, `air_<lang>` | as `ai`, `ai_kind`, `ai_<lang>` | AI text no reader may see yet (unreviewed figure text): searched for editors only |

use manualhive_core::query_code_key;
use manualhive_db::pages::IndexPage;
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer,
    TextAnalyzer, TokenStream, Tokenizer,
};
use tantivy::{Index, TantivyDocument, Term};

/// Analyzer of the `text` field (and of query words searched in it).
pub const TEXT_TOKENIZER: &str = "mh_text";

/// Tokens longer than this (in bytes) are dropped (hashes, base64 junk).
const MAX_TOKEN_LEN: usize = 48;

/// Languages with a stemmed field: ISO 639-1 code and Tantivy stemmer.
pub const STEM_LANGUAGES: &[(&str, Language)] = &[
    ("ar", Language::Arabic),
    ("da", Language::Danish),
    ("de", Language::German),
    ("el", Language::Greek),
    ("en", Language::English),
    ("es", Language::Spanish),
    ("fi", Language::Finnish),
    ("fr", Language::French),
    ("hu", Language::Hungarian),
    ("it", Language::Italian),
    ("nl", Language::Dutch),
    ("no", Language::Norwegian),
    ("pt", Language::Portuguese),
    ("ro", Language::Romanian),
    ("ru", Language::Russian),
    ("sv", Language::Swedish),
    ("ta", Language::Tamil),
    ("tr", Language::Turkish),
];

/// Index into [`STEM_LANGUAGES`] for a stored page language, if stemmed.
pub fn stem_index(lang: &str) -> Option<usize> {
    let lang = match lang {
        "nb" | "nn" => "no",
        other => other,
    };
    STEM_LANGUAGES.iter().position(|(code, _)| *code == lang)
}

/// Tokenizer name of a stemmed field.
pub fn stem_tokenizer_name(lang_code: &str) -> String {
    format!("mh_stem_{lang_code}")
}

/// Lowercase + ASCII folding on the simple (alphanumeric-run) tokenizer.
pub fn text_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build()
}

/// Lowercase, stem (the stemmers expect accents), then ASCII-fold, so a query
/// typed without accents still meets the stem.
pub fn stem_analyzer(lang: Language) -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(Stemmer::new(lang))
        .filter(AsciiFoldingFilter)
        .build()
}

/// Registers the analyzers with an index (needed after every open).
pub fn register_tokenizers(index: &Index) {
    let manager = index.tokenizers();
    manager.register(TEXT_TOKENIZER, text_analyzer());
    for (code, lang) in STEM_LANGUAGES {
        manager.register(&stem_tokenizer_name(code), stem_analyzer(*lang));
    }
}

/// Code keys of digitless, code-shaped tokens of an OCR'd page text: OCR
/// often reads `F05` as `FOS` (no digit left, so code extraction does not
/// store it), and a search for `F05`/`F-05` must still find that page. Uses
/// the query rule ([`query_code_key`]: all caps, `C`/`E`/`F`/`H`/`U` prefix,
/// one to three confusable characters, common words excluded), on the same
/// tokens the highlighter looks at. Born-digital pages are not expanded
/// (there `FOS` is a word more often than a misread code).
pub fn ocr_confusable_codes(text: &str) -> Vec<String> {
    let mut tokenizer = SimpleTokenizer::default();
    let mut stream = tokenizer.token_stream(text);
    let mut out = Vec::new();
    while stream.advance() {
        let t = stream.token();
        let raw = &text[t.offset_from..t.offset_to];
        if raw.bytes().any(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some(key) = query_code_key(raw) {
            out.push(key);
        }
    }
    out
}

/// Handles of every field.
#[derive(Debug, Clone)]
pub struct Fields {
    pub key: Field,
    pub doc: Field,
    pub page: Field,
    pub space: Field,
    pub device: Field,
    pub lang: Field,
    pub codes: Field,
    pub text: Field,
    /// Parallel to [`STEM_LANGUAGES`].
    pub stems: Vec<Field>,
    /// AI text, searched below the page text.
    pub ai: Field,
    /// `<kind>:<lang>` of each `ai` value, in the same order.
    pub ai_kind: Field,
    /// AI text stemmed in its language; parallel to [`STEM_LANGUAGES`].
    pub ai_stems: Vec<Field>,
    /// AI text no reader may see yet, searched for editors only;
    /// with its kinds and stems as for `ai`.
    pub air: Field,
    pub air_kind: Field,
    pub air_stems: Vec<Field>,
}

/// The schema of [`crate::SCHEMA_VERSION`].
pub fn build_schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let key = b.add_text_field("key", STRING);
    let doc = b.add_u64_field("doc", INDEXED | FAST | STORED);
    let page = b.add_u64_field("page", FAST | STORED);
    let space = b.add_u64_field("space", INDEXED | FAST | STORED);
    let device = b.add_u64_field("device", INDEXED | FAST | STORED);
    let lang = b.add_text_field("lang", STRING | STORED);
    let codes = b.add_text_field("codes", STRING | STORED);
    let text = b.add_text_field(
        "text",
        TextOptions::default().set_stored().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(TEXT_TOKENIZER)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        ),
    );
    let stems = STEM_LANGUAGES
        .iter()
        .map(|(code, _)| {
            b.add_text_field(
                &format!("text_{code}"),
                TextOptions::default().set_indexing_options(
                    TextFieldIndexing::default()
                        .set_tokenizer(&stem_tokenizer_name(code))
                        .set_index_option(IndexRecordOption::WithFreqs),
                ),
            )
        })
        .collect();
    let mut ai_fields = |name: &str| -> (Field, Field, Vec<Field>) {
        let text = b.add_text_field(
            name,
            TextOptions::default().set_stored().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(TEXT_TOKENIZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        let kind = b.add_text_field(&format!("{name}_kind"), STRING | STORED);
        let stems = STEM_LANGUAGES
            .iter()
            .map(|(code, _)| {
                b.add_text_field(
                    &format!("{name}_{code}"),
                    TextOptions::default().set_indexing_options(
                        TextFieldIndexing::default()
                            .set_tokenizer(&stem_tokenizer_name(code))
                            .set_index_option(IndexRecordOption::WithFreqs),
                    ),
                )
            })
            .collect();
        (text, kind, stems)
    };
    let (ai, ai_kind, ai_stems) = ai_fields("ai");
    let (air, air_kind, air_stems) = ai_fields("air");
    let fields = Fields {
        key,
        doc,
        page,
        space,
        device,
        lang,
        codes,
        text,
        stems,
        ai,
        ai_kind,
        ai_stems,
        air,
        air_kind,
        air_stems,
    };
    (b.build(), fields)
}

/// The unique key of a page.
pub fn page_key(document_id: i64, page_no: i64) -> String {
    format!("{document_id}:{page_no}")
}

pub fn id_u64(id: i64) -> u64 {
    u64::try_from(id).unwrap_or(0)
}

impl Fields {
    pub fn key_term(&self, document_id: i64, page_no: i64) -> Term {
        Term::from_field_text(self.key, &page_key(document_id, page_no))
    }

    pub fn doc_term(&self, document_id: i64) -> Term {
        Term::from_field_u64(self.doc, id_u64(document_id))
    }

    pub fn space_term(&self, space_id: i64) -> Term {
        Term::from_field_u64(self.space, id_u64(space_id))
    }

    pub fn device_term(&self, device_id: i64) -> Term {
        Term::from_field_u64(self.device, id_u64(device_id))
    }

    /// The Tantivy document of a page.
    pub fn document(&self, p: &IndexPage) -> TantivyDocument {
        let mut d = TantivyDocument::default();
        d.add_text(self.key, page_key(p.document_id, p.page_no));
        d.add_u64(self.doc, id_u64(p.document_id));
        d.add_u64(self.page, id_u64(p.page_no));
        d.add_u64(self.space, id_u64(p.space_id));
        // Stored text is clean already; this also covers rows written before.
        let text = manualhive_core::clean_text(&p.text);
        let mut devices = p.device_ids.clone();
        devices.sort_unstable();
        devices.dedup();
        for dev in devices {
            d.add_u64(self.device, id_u64(dev));
        }
        if let Some(lang) = &p.lang {
            d.add_text(self.lang, lang);
            if let Some(i) = stem_index(lang) {
                d.add_text(self.stems[i], text.as_ref());
            }
        }
        let mut codes = p.codes.clone();
        if p.ocr {
            codes.extend(ocr_confusable_codes(&text));
        }
        codes.sort();
        codes.dedup();
        for c in codes {
            d.add_text(self.codes, c);
        }
        d.add_text(self.text, text.as_ref());
        for t in &p.ai {
            // Text no reader may see yet goes to the editors' fields only.
            let (text, kind, stems) = if t.review {
                (self.air, self.air_kind, &self.air_stems)
            } else {
                (self.ai, self.ai_kind, &self.ai_stems)
            };
            d.add_text(text, &t.text);
            d.add_text(
                kind,
                match t.figure {
                    Some(id) => format!("{}:{}:{id}", t.kind, t.lang),
                    None => format!("{}:{}", t.kind, t.lang),
                },
            );
            if let Some(i) = stem_index(&t.lang) {
                d.add_text(stems[i], &t.text);
            }
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(mut a: TextAnalyzer, s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut ts = a.token_stream(s);
        while ts.advance() {
            out.push(ts.token().text.clone());
        }
        out
    }

    #[test]
    fn analyzers() {
        assert_eq!(
            tokens(text_analyzer(), "Détartrer: F-05, E24!"),
            ["detartrer", "f", "05", "e24"]
        );
        let de = stem_analyzer(Language::German);
        assert_eq!(tokens(de.clone(), "Entkalkung"), tokens(de, "entkalken"));
        let fr = stem_analyzer(Language::French);
        assert_eq!(tokens(fr, "détartrer"), ["detartr"]);
        assert_eq!(stem_index("nb"), stem_index("no"));
        assert_eq!(stem_index("xx"), None);
    }

    #[test]
    fn confusable_codes_of_ocr_text() {
        assert_eq!(
            ocr_confusable_codes("Message FOS affiché (EOI). SOS, HI, Fos, F05, ES"),
            ["F5", "E1"]
        );
        assert!(ocr_confusable_codes("Filter reinigen").is_empty());
    }
}
