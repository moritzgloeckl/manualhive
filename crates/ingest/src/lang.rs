//! Household languages and per-page language detection.
//!
//! The household languages (setting `languages`, ISO 639 codes chosen at
//! setup) restrict both OCR (tesseract `-l`) and detection: whatlang only
//! picks among them, which makes short texts far more reliable than an
//! open-ended guess. Pages with too little text get no language of their
//! own and inherit it from their neighbours once the document is processed
//! ([`smooth`]). Stored codes are ISO 639-1 where one exists.

use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use whatlang::{Detector, Lang};

use crate::IngestError;

/// Language table: ISO 639-1, ISO 639-3 (whatlang), tesseract traineddata.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("af", "afr", "afr"),
    ("ar", "ara", "ara"),
    ("be", "bel", "bel"),
    ("bg", "bul", "bul"),
    ("ca", "cat", "cat"),
    ("cs", "ces", "ces"),
    ("cy", "cym", "cym"),
    ("da", "dan", "dan"),
    ("de", "deu", "deu"),
    ("el", "ell", "ell"),
    ("en", "eng", "eng"),
    ("eo", "epo", "epo"),
    ("es", "spa", "spa"),
    ("et", "est", "est"),
    ("fa", "pes", "fas"),
    ("fi", "fin", "fin"),
    ("fr", "fra", "fra"),
    ("he", "heb", "heb"),
    ("hi", "hin", "hin"),
    ("hr", "hrv", "hrv"),
    ("hu", "hun", "hun"),
    ("hy", "hye", "hye"),
    ("id", "ind", "ind"),
    ("it", "ita", "ita"),
    ("ja", "jpn", "jpn"),
    ("ko", "kor", "kor"),
    ("la", "lat", "lat"),
    ("lt", "lit", "lit"),
    ("lv", "lav", "lav"),
    ("mk", "mkd", "mkd"),
    ("nb", "nob", "nor"),
    ("no", "nob", "nor"),
    ("nl", "nld", "nld"),
    ("pl", "pol", "pol"),
    ("pt", "por", "por"),
    ("ro", "ron", "ron"),
    ("ru", "rus", "rus"),
    ("sk", "slk", "slk"),
    ("sl", "slv", "slv"),
    ("sr", "srp", "srp"),
    ("sv", "swe", "swe"),
    ("th", "tha", "tha"),
    ("tl", "tgl", "tgl"),
    ("tr", "tur", "tur"),
    ("uk", "ukr", "ukr"),
    ("vi", "vie", "vie"),
    ("zh", "cmn", "chi_sim"),
];

fn entry(code: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let code = code.trim().to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|(one, three, tess)| *one == code || *three == code || *tess == code)
}

/// The code pages are stored under for a language code (ISO 639-1 where one
/// exists, e.g. `deu` → `de`); unknown codes come back lowercased.
pub fn page_code(code: &str) -> String {
    entry(code).map_or_else(
        || code.trim().to_ascii_lowercase(),
        |&(one, _, _)| one.to_owned(),
    )
}

/// The household languages, resolved for detection and OCR.
#[derive(Debug, Clone, PartialEq)]
pub struct Languages {
    /// As stored (lowercase), in order; unknown codes are kept here but
    /// play no part in detection or OCR.
    pub codes: Vec<String>,
    /// `(stored code, whatlang language)` for the codes whatlang knows.
    detect: Vec<(String, Lang)>,
}

impl Languages {
    /// Resolves household language codes (ISO 639-1 or -3).
    pub fn new<S: AsRef<str>>(codes: &[S]) -> Self {
        let mut out = Languages {
            codes: Vec::new(),
            detect: Vec::new(),
        };
        for c in codes {
            let c = c.as_ref().trim().to_ascii_lowercase();
            if c.is_empty() || out.codes.contains(&c) {
                continue;
            }
            if let Some(&(one, three, _)) = entry(&c)
                && let Some(lang) = Lang::from_code(three)
                && !out.detect.iter().any(|(_, l)| *l == lang)
            {
                out.detect.push((one.to_owned(), lang));
            }
            out.codes.push(c);
        }
        out
    }

    /// The household languages from the settings (`["en"]` when unset).
    pub fn load(conn: &Connection) -> Result<Self, IngestError> {
        let codes: Vec<String> =
            settings::get(conn, settings::LANGUAGES)?.unwrap_or_else(|| vec!["en".to_owned()]);
        Ok(Languages::new(&codes))
    }

    /// Tesseract language codes for the household languages, in order.
    pub fn tesseract_codes(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for c in &self.codes {
            if let Some(&(_, _, tess)) = entry(c)
                && !out.contains(&tess)
            {
                out.push(tess);
            }
        }
        out
    }

    /// Detects the language of a page's text among the household languages.
    /// `None` when the text is too short to tell (the page then inherits a
    /// neighbour's language, see [`smooth`]) or no household language is
    /// supported by the detector.
    pub fn detect(&self, text: &str) -> Option<String> {
        let letters = text.chars().filter(|c| c.is_alphabetic()).count();
        if letters == 0 {
            return None;
        }
        match self.detect.as_slice() {
            [] => None,
            [(code, _)] => Some(code.clone()),
            many => {
                if letters < MIN_LETTERS {
                    return None;
                }
                let sample: String = text.chars().take(MAX_SAMPLE_CHARS).collect();
                let detector = Detector::with_allowlist(many.iter().map(|(_, l)| *l).collect());
                let info = detector.detect(&sample)?;
                if info.confidence() < MIN_CONFIDENCE {
                    return None;
                }
                many.iter()
                    .find(|(_, l)| *l == info.lang())
                    .map(|(c, _)| c.clone())
            }
        }
    }
}

/// Detects a text's language among every language this module knows (not
/// only the household's, unlike [`Languages::detect`], whose answer is
/// always one of the household languages). Used by the slim edition
/// to tell pages in other languages apart. `None` when the text
/// has fewer than [`MIN_LETTERS`] letters or the detector is not sure
/// (whatlang's `is_reliable`): callers treat that as "unknown", never as
/// "another language".
pub fn detect_any(text: &str) -> Option<String> {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if letters < MIN_LETTERS {
        return None;
    }
    static DETECTOR: std::sync::OnceLock<(Detector, Vec<(Lang, &'static str)>)> =
        std::sync::OnceLock::new();
    let (detector, codes) = DETECTOR.get_or_init(|| {
        let mut codes: Vec<(Lang, &'static str)> = Vec::new();
        for &(one, three, _) in LANGUAGES {
            if let Some(lang) = Lang::from_code(three)
                && !codes.iter().any(|(l, _)| *l == lang)
            {
                codes.push((lang, one));
            }
        }
        (
            Detector::with_allowlist(codes.iter().map(|(l, _)| *l).collect()),
            codes,
        )
    });
    let sample: String = text.chars().take(MAX_SAMPLE_CHARS).collect();
    let info = detector.detect(&sample)?;
    if !info.is_reliable() {
        return None;
    }
    codes
        .iter()
        .find(|(l, _)| *l == info.lang())
        .map(|(_, c)| (*c).to_owned())
}

/// Whether two language codes name the same language (ISO 639-1 or -3,
/// any case; Norwegian `no`/`nb`/`nn` count as one).
pub fn same_language(a: &str, b: &str) -> bool {
    let norm = |l: &str| match page_code(l).as_str() {
        "nb" | "nn" => "no".to_owned(),
        other => other.to_owned(),
    };
    norm(a) == norm(b)
}

/// Fewer letters than this: too short to detect (page inherits).
pub const MIN_LETTERS: usize = 40;
/// Below this whatlang confidence the guess is not used (page inherits).
const MIN_CONFIDENCE: f64 = 0.1;
/// Detection looks at the start of long pages only.
const MAX_SAMPLE_CHARS: usize = 4000;

/// A page as seen by [`smooth`].
#[derive(Debug, Clone, PartialEq)]
pub struct PageLang {
    pub page_no: i64,
    pub has_text: bool,
    pub lang: Option<String>,
}

/// Neighbour smoothing: every page with some text but no language of its
/// own takes the language of the nearest page that has one (the previous
/// page on a tie). Pages without any text keep none. Returns
/// `(page_no, language)` for the pages to update.
pub fn smooth(pages: &[PageLang]) -> Vec<(i64, String)> {
    let mut sorted: Vec<&PageLang> = pages.iter().collect();
    sorted.sort_by_key(|p| p.page_no);
    let known: Vec<(usize, &str)> = sorted
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.lang.as_deref().map(|l| (i, l)))
        .collect();
    if known.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, p) in sorted.iter().enumerate() {
        if p.lang.is_some() || !p.has_text {
            continue;
        }
        // First known page at or after i; candidates: it and the one before.
        let k = known.partition_point(|&(j, _)| j < i);
        let after = known.get(k);
        let before = k.checked_sub(1).and_then(|k| known.get(k));
        let pick = match (before, after) {
            (Some(b), Some(a)) => {
                if a.0 - i < i - b.0 {
                    a
                } else {
                    b
                }
            }
            (Some(b), None) => b,
            (None, Some(a)) => a,
            (None, None) => continue,
        };
        out.push((p.page_no, pick.1.to_owned()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_codes() {
        assert_eq!(page_code("deu"), "de");
        assert_eq!(page_code(" EN "), "en");
        assert_eq!(page_code("no"), "no");
        assert_eq!(page_code("xx"), "xx");
    }

    const EN: &str = "Read these instructions carefully before using the appliance and keep them for future reference.";
    const DE: &str = "Lesen Sie diese Anleitung sorgfältig, bevor Sie das Gerät benutzen, und bewahren Sie sie auf.";
    const FR: &str = "Lisez attentivement ces instructions avant d'utiliser l'appareil et conservez-les pour plus tard.";

    #[test]
    fn resolves_codes_for_detection_and_tesseract() {
        let l = Languages::new(&["DE", "en", "deu", "fr", "xx", "nb", "zh"]);
        assert_eq!(l.codes, ["de", "en", "deu", "fr", "xx", "nb", "zh"]);
        assert_eq!(l.tesseract_codes(), ["deu", "eng", "fra", "nor", "chi_sim"]);
        let detect: Vec<&str> = l.detect.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(detect, ["de", "en", "fr", "nb", "zh"]);
        assert!(Languages::new::<&str>(&[]).tesseract_codes().is_empty());
    }

    #[test]
    fn detects_among_household_languages() {
        let l = Languages::new(&["de", "en", "fr"]);
        assert_eq!(l.detect(EN).as_deref(), Some("en"));
        assert_eq!(l.detect(DE).as_deref(), Some("de"));
        assert_eq!(l.detect(FR).as_deref(), Some("fr"));
        // Too short, or no letters at all: inherit later.
        assert_eq!(l.detect("Seite 3 – E24"), None);
        assert_eq!(l.detect("  12  "), None);
        // Restricted: an Italian text is classified as one of the three.
        let it =
            "Leggere attentamente le istruzioni prima di utilizzare l'apparecchio e conservarle.";
        assert!(l.detect(it).is_some());
    }

    #[test]
    fn open_detection_tells_any_language_or_nothing() {
        assert_eq!(detect_any(EN).as_deref(), Some("en"));
        assert_eq!(detect_any(DE).as_deref(), Some("de"));
        assert_eq!(detect_any(FR).as_deref(), Some("fr"));
        let it =
            "Leggere attentamente le istruzioni prima di utilizzare l'apparecchio e conservarle.";
        assert_eq!(detect_any(it).as_deref(), Some("it"));
        let es = "Lea atentamente estas instrucciones antes de utilizar el aparato y guárdelas.";
        assert_eq!(detect_any(es).as_deref(), Some("es"));
        // Too short to tell.
        assert_eq!(detect_any("Fig. 3 – E24"), None);
        assert!(same_language("nb", "no"));
        assert!(same_language("deu", "DE"));
        assert!(!same_language("de", "en"));
    }

    #[test]
    fn a_single_household_language_needs_no_detection() {
        let l = Languages::new(&["de"]);
        assert_eq!(l.detect("E24").as_deref(), Some("de"));
        assert_eq!(l.detect(EN).as_deref(), Some("de"));
        assert_eq!(l.detect("42"), None);
        assert_eq!(Languages::new(&["xx"]).detect(EN), None);
    }

    fn p(page_no: i64, has_text: bool, lang: Option<&str>) -> PageLang {
        PageLang {
            page_no,
            has_text,
            lang: lang.map(str::to_owned),
        }
    }

    #[test]
    fn short_pages_inherit_from_the_nearest_neighbour() {
        let pages = [
            p(1, true, None), // before the first known page → next (de)
            p(2, true, Some("de")),
            p(3, true, None), // tie between 2 (de) and 4 (en) → previous
            p(4, true, Some("en")),
            p(5, true, None),  // nearer to 4
            p(6, true, None),  // tie 4/8 → previous (en)
            p(7, false, None), // blank: stays without a language
            p(8, true, Some("fr")),
            p(9, true, None), // after the last known page → fr
        ];
        let mut got = smooth(&pages);
        got.sort();
        let want: Vec<(i64, String)> = [(1, "de"), (3, "de"), (5, "en"), (6, "en"), (9, "fr")]
            .iter()
            .map(|&(n, l)| (n, l.to_owned()))
            .collect();
        assert_eq!(got, want);
        assert!(smooth(&[p(1, true, None)]).is_empty());
        assert!(smooth(&[]).is_empty());
    }
}
