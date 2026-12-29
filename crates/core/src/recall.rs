//! Recall matching: does an official recall notice (US CPSC,
//! EU Safety Gate) plausibly concern one of the household's devices?
//!
//! The matcher is deliberately conservative; every result is only a
//! *suggestion* an editor confirms or dismisses, and "no match" never
//! means "safe" (model numbers in recall notices are mostly free text).
//!
//! 1. **Barcode** — a GTIN-8/12/13/14 (EAN/UPC) of the device equal to one
//!    the notice lists is [`Confidence::Strong`] on its own.
//! 2. **Brand gate** — otherwise the device's brand key (its
//!    [`normalize_brand`] key, the brand's aliases and a small built-in
//!    alias table) must equal a run of one to four consecutive folded words
//!    of the notice's brand, title or product name ("Black & Decker",
//!    "BLACK+DECKER" and "Black Decker" all give `blackdecker`). A device
//!    without a brand never passes. Brand-only matches are never shown.
//! 3. **Model evidence** — the device's model key (upper case, no spaces
//!    or separators) must be model-like: 4 to 30 letters and digits with at
//!    least one of each, or (compared with the notice's explicit model
//!    field only) 5 to 14 digits. Model-like tokens are taken from every
//!    field of the notice (and pairs of neighbouring tokens, for "WDT 750"
//!    written with a space). The same key is [`Confidence::Likely`]; a
//!    prefix family ("KDTM354" vs "KDTM354DSS", at least 5 shared
//!    characters and 60 % of the longer key, or a wildcard stem such as
//!    "DWA110XX" / "DWA110*") is [`Confidence::Possible`]. Units such as
//!    "120V" or "2000MAH" are never model tokens.
//! 4. **Purchase date** can only lower confidence: a device bought more
//!    than a year after the recall date goes down one level (never below
//!    "possible").

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::gs1::gtin14_key;
use crate::normalize::{folded_words, normalize_model};

/// How sure a match is (ordered: `Possible < Likely < Strong`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Brand plus a model family (prefix or wildcard).
    Possible,
    /// Brand plus the exact model key.
    Likely,
    /// The barcode (EAN/UPC) is the same.
    Strong,
}

impl Confidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Confidence::Possible => "possible",
            Confidence::Likely => "likely",
            Confidence::Strong => "strong",
        }
    }

    pub fn parse(s: &str) -> Option<Confidence> {
        [Confidence::Possible, Confidence::Likely, Confidence::Strong]
            .into_iter()
            .find(|c| c.as_str() == s)
    }

    /// One level down, never below [`Confidence::Possible`].
    pub const fn lower(self) -> Confidence {
        match self {
            Confidence::Strong => Confidence::Likely,
            _ => Confidence::Possible,
        }
    }
}

/// What the match rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Barcode,
    Model,
    Family,
}

impl Basis {
    pub const fn as_str(self) -> &'static str {
        match self {
            Basis::Barcode => "barcode",
            Basis::Model => "model",
            Basis::Family => "family",
        }
    }

    pub fn parse(s: &str) -> Option<Basis> {
        [Basis::Barcode, Basis::Model, Basis::Family]
            .into_iter()
            .find(|b| b.as_str() == s)
    }
}

/// A match of one device and one recall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallMatch {
    pub confidence: Confidence,
    pub basis: Basis,
    /// The notice's text that matched, as written there (for highlighting).
    pub matched: Vec<String>,
    /// The device was bought more than a year after the recall date, so
    /// the confidence was lowered.
    pub lowered_by_purchase_date: bool,
}

/// A recall notice as stored (only the fields the matcher reads).
#[derive(Debug, Clone, Copy, Default)]
pub struct RecallFields<'a> {
    pub title: &'a str,
    /// Brand, manufacturer, importer and distributor names.
    pub brand: &'a str,
    /// Product names.
    pub product: &'a str,
    /// The explicit model field(s).
    pub model: &'a str,
    /// Free text that may name models (descriptions, batch numbers).
    pub details: &'a str,
    /// Barcodes as listed (validated GTINs).
    pub barcodes: &'a [String],
    /// `YYYY-MM-DD`.
    pub date: Option<&'a str>,
}

/// Brand spellings a notice may use for a brand key, beyond what the
/// folding already joins (`De'Longhi`, `BLACK+DECKER`). Keys are
/// [`crate::normalize_brand`] keys.
pub const BRAND_ALIASES: &[(&str, &[&str])] = &[
    ("hp", &["hewlettpackard"]),
    ("ge", &["generalelectric", "geappliances"]),
    ("blackdecker", &["blackanddecker"]),
    ("bosch", &["bsh", "robertbosch"]),
    ("siemens", &["bsh"]),
    ("neff", &["bsh"]),
    ("gaggenau", &["bsh"]),
    ("lg", &["lgelectronics"]),
    ("delonghi", &["delonghiappliances"]),
    ("kitchenaid", &["whirlpool"]),
    ("maytag", &["whirlpool"]),
];

/// Units that look like model tokens ("120V", "2000MAH", "10IN").
const UNITS: &[&str] = &[
    "V", "W", "KW", "MAH", "AH", "MM", "CM", "M", "IN", "INCH", "FT", "HZ", "KG", "G", "LB", "LBS",
    "OZ", "ML", "L", "GB", "TB", "MB", "PSI", "BTU", "RPM", "PCS", "PC", "PK", "CT",
];

/// Longest model key considered.
const MAX_KEY: usize = 30;
/// Shortest shared prefix of a model family.
const MIN_FAMILY: usize = 5;

/// A device as the matcher sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceKey {
    /// Brand keys: the brand's own, its aliases and the built-in ones.
    pub brands: Vec<String>,
    /// The model key, when model-like.
    pub model: Option<String>,
    /// The model key is digits only (compared with explicit model fields
    /// only).
    pub model_digits: bool,
    /// GTIN-14 keys of the device's barcodes.
    pub gtins: Vec<String>,
    /// Days since 1970-01-01.
    pub purchase_day: Option<i64>,
}

impl DeviceKey {
    /// `brand_key`: the brand's [`crate::normalize_brand`] key;
    /// `aliases`: alias keys stored for that brand; `barcodes`: whatever
    /// the device's barcode fields hold (invalid ones are ignored).
    pub fn new(
        brand_key: Option<&str>,
        aliases: &[String],
        model: Option<&str>,
        barcodes: &[String],
        purchase_date: Option<&str>,
    ) -> DeviceKey {
        let mut brands: Vec<String> = Vec::new();
        let mut add = |k: &str| {
            if k.len() >= 2 && !brands.iter().any(|b| b == k) {
                brands.push(k.to_owned());
            }
        };
        if let Some(b) = brand_key.filter(|b| !b.is_empty()) {
            add(b);
            for a in aliases {
                add(a);
            }
            // Both ways: a "General Electric" device also matches "GE".
            for (key, extra) in BRAND_ALIASES {
                if *key == b || extra.contains(&b) {
                    add(key);
                    for e in *extra {
                        add(e);
                    }
                }
            }
        }
        let (model, model_digits) = match model.map(device_model_key) {
            Some(Some((k, digits))) => (Some(k), digits),
            _ => (None, false),
        };
        let mut gtins: Vec<String> = barcodes.iter().filter_map(|b| barcode_key(b)).collect();
        gtins.sort();
        gtins.dedup();
        DeviceKey {
            brands,
            model,
            model_digits,
            gtins,
            purchase_day: purchase_date.and_then(day_number),
        }
    }
}

/// The GTIN-14 key of a barcode as written (spaces and dashes ignored).
pub fn barcode_key(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    gtin14_key(&digits)
}

/// Every valid GTIN in a free-text barcode field ("4006381333931, 0012345678905").
pub fn barcodes_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split(|c: char| !c.is_ascii_digit()) {
        if barcode_key(part).is_some() && !out.iter().any(|o| o == part) {
            out.push(part.to_owned());
        }
    }
    out
}

/// The device's model key and whether it is digits only; `None` when not
/// model-like.
fn device_model_key(model: &str) -> Option<(String, bool)> {
    let key: String = normalize_model(model)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    match kind(&key)? {
        TokenKind::Mixed => Some((key, false)),
        TokenKind::Digits => Some((key, true)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// Letters and digits.
    Mixed,
    /// 5 to 14 digits.
    Digits,
}

fn kind(key: &str) -> Option<TokenKind> {
    if key.len() < 4 || key.len() > MAX_KEY || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let letters = key.bytes().any(|b| b.is_ascii_alphabetic());
    let digits = key.bytes().any(|b| b.is_ascii_digit());
    if letters && digits {
        if is_unit(key) {
            return None;
        }
        return Some(TokenKind::Mixed);
    }
    if digits && (5..=14).contains(&key.len()) {
        return Some(TokenKind::Digits);
    }
    None
}

/// "120V", "2000MAH", "3X10CM": a number with a unit.
fn is_unit(key: &str) -> bool {
    let rest = key.trim_start_matches(|c: char| c.is_ascii_digit() || c == 'X');
    let num = &key[..key.len() - rest.len()];
    !num.is_empty() && num.as_bytes()[0].is_ascii_digit() && UNITS.contains(&rest)
}

/// A raw token of a notice and whether only spaces separate it from the
/// one before.
struct Raw<'a> {
    text: &'a str,
    joined_to_previous: bool,
}

fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            ',' | ';'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '/'
                | '\\'
                | '|'
                | ':'
                | '&'
                | '+'
                | '"'
                | '\''
                | '“'
                | '”'
                | '‘'
                | '’'
                | '`'
                | '…'
                | '='
                | '<'
                | '>'
        )
}

fn raw_tokens(text: &str) -> Vec<Raw<'_>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut gap_spaces_only = false;
    let mut gap_len = 0usize;
    for (i, c) in text.char_indices() {
        if is_separator(c) {
            if let Some(s) = start.take() {
                out.push(Raw {
                    text: &text[s..i],
                    joined_to_previous: gap_spaces_only && gap_len > 0,
                });
                gap_spaces_only = true;
                gap_len = 0;
            }
            if c != ' ' {
                gap_spaces_only = false;
            }
            gap_len += 1;
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push(Raw {
            text: &text[s..],
            joined_to_previous: gap_spaces_only && gap_len > 0,
        });
    }
    out
}

/// A token's key and wildcard stem: `DW-1234.` → `DW1234`; `DWA110XX` and
/// `DWA110*` → stem `DWA110`.
fn token_key(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim_matches(|c: char| matches!(c, '.' | '-' | '_' | '#' | '!' | '?'));
    let star = trimmed.ends_with('*');
    let core = trimmed.trim_end_matches('*');
    let key: String = core
        .chars()
        .filter(|c| !matches!(c, '-' | '.' | '_'))
        .flat_map(char::to_uppercase)
        .collect();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let stem = if star {
        Some(key.clone())
    } else if key.len() >= MIN_FAMILY + 2 && key.ends_with("XX") {
        Some(key.trim_end_matches('X').to_owned())
    } else {
        None
    };
    let stem = stem.filter(|s| s.len() >= MIN_FAMILY && kind(s) == Some(TokenKind::Mixed));
    Some((key, stem))
}

/// A notice prepared for matching against many devices.
#[derive(Debug, Clone, Default)]
pub struct Prepared {
    /// Concatenated runs of 1–4 folded words of brand, title and product.
    brand_runs: HashSet<String>,
    /// Letters-and-digits keys (singles and pairs) → text as written.
    exact: HashMap<String, String>,
    /// Digit-only keys of the explicit model field → text as written.
    exact_digits: HashMap<String, String>,
    /// Single letters-and-digits keys (and wildcard stems) for families.
    family: Vec<(String, String, bool)>,
    barcodes: Vec<(String, String)>,
    day: Option<i64>,
}

impl Prepared {
    pub fn new(r: &RecallFields<'_>) -> Prepared {
        let mut p = Prepared {
            day: r.date.and_then(day_number),
            ..Prepared::default()
        };
        for text in [r.brand, r.title, r.product] {
            let words = folded_words(text);
            for i in 0..words.len() {
                let mut run = String::new();
                for w in words.iter().skip(i).take(4) {
                    run.push_str(w);
                    p.brand_runs.insert(run.clone());
                }
            }
        }
        for (text, strict) in [
            (r.model, true),
            (r.product, false),
            (r.title, false),
            (r.details, false),
        ] {
            p.add_tokens(text, strict);
        }
        for b in r.barcodes {
            if let Some(k) = barcode_key(b) {
                p.barcodes.push((k, b.clone()));
            }
        }
        p
    }

    fn add_tokens(&mut self, text: &str, strict: bool) {
        let raws = raw_tokens(text);
        let mut prev: Option<(String, &str)> = None;
        for raw in &raws {
            let Some((key, stem)) = token_key(raw.text) else {
                prev = None;
                continue;
            };
            match kind(&key) {
                Some(TokenKind::Mixed) => {
                    self.exact
                        .entry(key.clone())
                        .or_insert_with(|| raw.text.to_owned());
                    self.family.push((key.clone(), raw.text.to_owned(), false));
                }
                Some(TokenKind::Digits) if strict => {
                    self.exact_digits
                        .entry(key.clone())
                        .or_insert_with(|| raw.text.to_owned());
                }
                _ => {}
            }
            if let Some(stem) = stem {
                self.family.push((stem, raw.text.to_owned(), true));
            }
            if raw.joined_to_previous
                && let Some((pk, ptext)) = &prev
            {
                let pair = format!("{pk}{key}");
                if pair.len() <= 24 && kind(&pair) == Some(TokenKind::Mixed) {
                    let start = ptext.as_ptr() as usize - text.as_ptr() as usize;
                    let end = raw.text.as_ptr() as usize - text.as_ptr() as usize + raw.text.len();
                    self.exact
                        .entry(pair)
                        .or_insert_with(|| text[start..end].to_owned());
                }
            }
            prev = Some((key, raw.text));
        }
    }

    /// Whether the notice names one of the device's brand keys.
    pub fn brand_matches(&self, device: &DeviceKey) -> bool {
        device.brands.iter().any(|b| self.brand_runs.contains(b))
    }

    /// The match of `device` and this notice, if any.
    pub fn matches(&self, device: &DeviceKey) -> Option<RecallMatch> {
        let found = self
            .barcode_match(device)
            .or_else(|| self.model_match(device))?;
        Some(self.after_purchase_date(found, device))
    }

    fn barcode_match(&self, device: &DeviceKey) -> Option<RecallMatch> {
        let (_, text) = self
            .barcodes
            .iter()
            .find(|(k, _)| device.gtins.iter().any(|g| g == k))?;
        Some(RecallMatch {
            confidence: Confidence::Strong,
            basis: Basis::Barcode,
            matched: vec![text.clone()],
            lowered_by_purchase_date: false,
        })
    }

    fn model_match(&self, device: &DeviceKey) -> Option<RecallMatch> {
        let model = device.model.as_deref()?;
        if !self.brand_matches(device) {
            return None;
        }
        let exact = if device.model_digits {
            self.exact_digits.get(model)
        } else {
            self.exact.get(model)
        };
        if let Some(text) = exact {
            return Some(RecallMatch {
                confidence: Confidence::Likely,
                basis: Basis::Model,
                matched: vec![text.clone()],
                lowered_by_purchase_date: false,
            });
        }
        if device.model_digits {
            return None;
        }
        let mut matched: Vec<String> = Vec::new();
        for (key, text, wildcard) in &self.family {
            let hit = if *wildcard {
                model.starts_with(key.as_str()) && model.len() > key.len()
            } else {
                family(key, model)
            };
            if hit && !matched.contains(text) {
                matched.push(text.clone());
            }
        }
        (!matched.is_empty()).then_some(RecallMatch {
            confidence: Confidence::Possible,
            basis: Basis::Family,
            matched,
            lowered_by_purchase_date: false,
        })
    }

    fn after_purchase_date(&self, mut m: RecallMatch, device: &DeviceKey) -> RecallMatch {
        if let (Some(bought), Some(recalled)) = (device.purchase_day, self.day)
            && bought > recalled + 365
        {
            let lowered = m.confidence.lower();
            if lowered != m.confidence {
                m.confidence = lowered;
                m.lowered_by_purchase_date = true;
            }
        }
        m
    }
}

/// `a` and `b` are one model family: one is a prefix of the other, at
/// least [`MIN_FAMILY`] characters and 60 % of the longer one.
fn family(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() < long.len()
        && short.len() >= MIN_FAMILY
        && short.len() * 10 >= long.len() * 6
        && long.starts_with(short)
}

/// Days since 1970-01-01 of a `YYYY-MM-DD` date (the first ten characters).
pub fn day_number(date: &str) -> Option<i64> {
    let d = date.get(..10)?;
    let mut parts = d.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let n = era * 146_097 + doe - 719_468;
    // 2026-02-31 is not a day.
    (date_of_day(n) == d).then_some(n)
}

/// The `YYYY-MM-DD` date of a day number ([`day_number`]'s inverse).
pub fn date_of_day(z: i64) -> String {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize_brand;

    fn dev(brand: &str, model: &str) -> DeviceKey {
        DeviceKey::new(Some(&normalize_brand(brand)), &[], Some(model), &[], None)
    }

    fn rec<'a>(
        title: &'a str,
        brand: &'a str,
        product: &'a str,
        details: &'a str,
    ) -> RecallFields<'a> {
        RecallFields {
            title,
            brand,
            product,
            details,
            ..RecallFields::default()
        }
    }

    fn conf(r: &RecallFields<'_>, d: &DeviceKey) -> Option<Confidence> {
        Prepared::new(r).matches(d).map(|m| m.confidence)
    }

    /// A labelled set modelled on real notices (CPSC titles and
    /// descriptions, Safety Gate fields): each line is a device, a notice
    /// and the expected outcome.
    #[test]
    fn labelled_set() {
        use Confidence::*;
        let dewalt = rec(
            "Black & Decker Recalls Over One Million of Certain DEWALT 10\u{201d} Circular Saw \
             Blades Due to Risk of Serious Injury",
            "",
            "DEWALT DWA11060 and DWA11080 10\u{201d} Circular Saw Blades",
            "This recall involves DEWALT 10\u{201d} circular saw blades, models DWA11060 and \
             DWA11080. The model number is printed on the blade.",
        );
        let nutri = rec(
            "Capital Brands Recalls About 31.5 Million Nutribullet 600 and 900 Series Blenders",
            "Capital Brands Distribution, LLC, of Los Angeles, California",
            "Nutribullet 600 and 900 series personal blenders",
            "Model numbers NB-101B, NB-101S, NB-201 and N12-1001 are printed on the base.",
        );
        let coleman = rec(
            "Coleman Recalls Camping Stoves Due to Risk of Serious Injury or Death from Fire",
            "The Coleman Company, Inc., of Wichita, Kansas",
            "Coleman 424 Dual Fuel and 425 Single Fuel 2 Burner Camping Stoves",
            "Model numbers 424-700, 425F499 and 425E499T are located on the fuel tank.",
        );
        let ge = rec(
            "GE Appliances Recalls Gas Ranges Due to Fire Hazard",
            "GE Appliances, a Haier company, of Louisville, Kentucky",
            "GE Profile Gas Ranges",
            "Models PGB911SEJSS and JGB735SPSS, serial numbers starting with ZA or ZB. \
             Also models JGB860xx.",
        );
        let anker = rec(
            "Fantasia Trading Recalls AnkerWork Speakers Due to Risk of Serious Injury from \
             Overheating",
            "",
            "AnkerWork S500 Portable Conference Speakers",
            "Model number A3305 is printed on the bottom. Rated 5V, 2000mAh.",
        );
        let kitchen = rec(
            "KitchenAid Recalls Stand Mixers",
            "Whirlpool Corporation, of Benton Harbor, Michigan",
            "KitchenAid 5-Quart Tilt-Head Stand Mixers",
            "Model numbers start with KSM150 and KSM155; KSM150PS is the most common.",
        );
        let gear = rec("Gear recall", "Geared Ltd", "Geared XGB911 toy", "");
        let acme = rec(
            "Acme Recalls Drills",
            "Acme",
            "Acme drills",
            "Not compatible with Bosch GSR12V batteries",
        );
        let cases: Vec<(&str, DeviceKey, &RecallFields<'_>, Option<Confidence>)> = vec![
            // True positives.
            (
                "exact model in product",
                dev("DeWalt", "DWA11060"),
                &dewalt,
                Some(Likely),
            ),
            (
                "exact model, hyphenated device",
                dev("DEWALT", "DWA-11080"),
                &dewalt,
                Some(Likely),
            ),
            (
                "variant suffix of a listed model",
                dev("Dewalt", "DWA11060B"),
                &dewalt,
                Some(Possible),
            ),
            (
                "model in description",
                dev("nutribullet", "NB-101B"),
                &nutri,
                Some(Likely),
            ),
            (
                "model with dots",
                dev("NutriBullet", "NB.201"),
                &nutri,
                Some(Likely),
            ),
            (
                "digits model in details is not enough",
                dev("Coleman", "424-700"),
                &coleman,
                None,
            ),
            (
                "letters and digits model",
                dev("Coleman", "425F499"),
                &coleman,
                Some(Likely),
            ),
            (
                "family: listed model longer",
                dev("Coleman", "425E499"),
                &coleman,
                Some(Possible),
            ),
            (
                "wildcard family",
                dev("GE", "JGB860SEJSS"),
                &ge,
                Some(Possible),
            ),
            (
                "exact model, alias brand",
                dev("General Electric", "PGB911SEJSS"),
                &ge,
                Some(Likely),
            ),
            (
                "model in description",
                dev("AnkerWork", "A3305"),
                &anker,
                Some(Likely),
            ),
            (
                "parent company in brand field",
                dev("KitchenAid", "KSM150PS"),
                &kitchen,
                Some(Likely),
            ),
            (
                "family stem in text",
                dev("KitchenAid", "KSM155GB"),
                &kitchen,
                Some(Possible),
            ),
            // True negatives (false positives the matcher must avoid).
            (
                "other brand, same model",
                dev("Makita", "DWA11060"),
                &dewalt,
                None,
            ),
            ("brand only", dev("DeWalt", "DCD771C2"), &dewalt, None),
            (
                "no model on the device",
                DeviceKey::new(Some("dewalt"), &[], None, &[], None),
                &dewalt,
                None,
            ),
            (
                "no brand on the device",
                DeviceKey::new(None, &[], Some("DWA11060"), &[], None),
                &dewalt,
                None,
            ),
            (
                "unit is not a model",
                dev("AnkerWork", "2000MAH"),
                &anker,
                None,
            ),
            ("short model", dev("AnkerWork", "S50"), &anker, None),
            // An accepted miss: the sub-brand is written as one word.
            (
                "brand inside a longer brand word",
                dev("Anker", "A3305"),
                &anker,
                None,
            ),
            (
                "neighbour model too short a prefix",
                dev("Nutribullet", "NB-1015"),
                &nutri,
                None,
            ),
            (
                "brand word inside another word",
                dev("GE", "XGB911"),
                &gear,
                None,
            ),
            (
                "brand in description only",
                dev("Bosch", "GSR12V"),
                &acme,
                None,
            ),
        ];
        for (what, d, r, want) in cases {
            assert_eq!(conf(r, &d), want, "{what}");
        }
    }

    #[test]
    fn safety_gate_fields() {
        // Brand, explicit model field, barcode (EU notices).
        let barcodes = vec!["5390946202602".to_owned()];
        let helmet = RecallFields {
            title: "Bicycle helmet",
            brand: "VERVE ",
            product: "Bicycle helmet Bike Helmet",
            model: "207089  ",
            details: "Colour: Black Size: 58 - 61cm",
            barcodes: &barcodes,
            date: Some("2026-12-15"),
        };
        let p = Prepared::new(&helmet);
        // Digit-only model from the explicit field.
        let m = p.matches(&dev("Verve", "207089")).unwrap();
        assert_eq!((m.confidence, m.basis), (Confidence::Likely, Basis::Model));
        assert_eq!(m.matched, ["207089"]);
        // The barcode alone is strong, whatever the brand.
        let by_code = DeviceKey::new(None, &[], None, &["5390946202602".into()], None);
        let m = p.matches(&by_code).unwrap();
        assert_eq!(
            (m.confidence, m.basis),
            (Confidence::Strong, Basis::Barcode)
        );
        // UPC-A written as EAN-13 with a leading zero is the same GTIN.
        let upc = vec!["036000291452".to_owned()];
        let r = RecallFields {
            barcodes: &upc,
            ..helmet
        };
        let d = DeviceKey::new(None, &[], None, &["0036000291452".into()], None);
        assert_eq!(conf(&r, &d), Some(Confidence::Strong));
        // A wrong check digit is never a barcode.
        let d = DeviceKey::new(None, &[], None, &["5390946202603".into()], None);
        assert_eq!(conf(&helmet, &d), None);
        // Digit-only device models never match free text.
        let r = RecallFields {
            model: "",
            details: "Article 207089",
            ..helmet
        };
        assert_eq!(conf(&r, &dev("Verve", "207089")), None);
    }

    #[test]
    fn purchase_date_only_lowers() {
        let r = RecallFields {
            title: "Acme Recalls Heaters",
            brand: "Acme",
            details: "Model HX2000",
            date: Some("2024-01-10"),
            ..RecallFields::default()
        };
        let p = Prepared::new(&r);
        let early = DeviceKey::new(Some("acme"), &[], Some("HX2000"), &[], Some("2023-05-01"));
        let late = DeviceKey::new(Some("acme"), &[], Some("HX2000"), &[], Some("2025-06-01"));
        assert_eq!(p.matches(&early).unwrap().confidence, Confidence::Likely);
        let m = p.matches(&late).unwrap();
        assert_eq!(m.confidence, Confidence::Possible);
        assert!(m.lowered_by_purchase_date);
        // Never below "possible" and never removes a match.
        let fam = DeviceKey::new(Some("acme"), &[], Some("HX2000B"), &[], Some("2030-01-01"));
        let m = p.matches(&fam).unwrap();
        assert_eq!(m.confidence, Confidence::Possible);
        assert!(!m.lowered_by_purchase_date);
    }

    #[test]
    fn pairs_and_aliases() {
        let r = rec(
            "Example Recalls Dishwashers",
            "Example Home Appliances",
            "Dishwashers",
            "model WDT 750 and WDT-780",
        );
        assert_eq!(
            conf(&r, &dev("Example", "WDT750")),
            Some(Confidence::Likely)
        );
        assert_eq!(
            conf(&r, &dev("Example", "WDT780")),
            Some(Confidence::Likely)
        );
        let m = Prepared::new(&r)
            .matches(&dev("Example", "WDT750"))
            .unwrap();
        assert_eq!(m.matched, ["WDT 750"]);
        // A brand alias stored for the device's brand opens the gate.
        let r = rec("Recall", "Zeta Werke", "", "Model ZK1234");
        let d = DeviceKey::new(Some("zk"), &["zetawerke".into()], Some("ZK1234"), &[], None);
        assert_eq!(conf(&r, &d), Some(Confidence::Likely));
        // Folding: BLACK+DECKER, Black & Decker.
        let r = rec("BLACK+DECKER Recalls Toasters", "", "", "Model TO1313SBD");
        assert_eq!(
            conf(&r, &dev("Black & Decker", "TO1313SBD")),
            Some(Confidence::Likely)
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(day_number("1970-01-01"), Some(0));
        assert_eq!(day_number("2026-12-19T00:00:00"), Some(20_806));
        assert_eq!(date_of_day(20_806), "2026-12-19");
        assert_eq!(date_of_day(day_number("2024-02-29").unwrap()), "2024-02-29");
        assert_eq!(day_number("2026-13-01"), None);
        assert_eq!(day_number("2026-02-29"), None);
        assert_eq!(day_number("26-1-1"), None);
        assert_eq!(
            barcodes_in("5390946202602, 123, 4006381333931"),
            ["5390946202602", "4006381333931"]
        );
        assert!(is_unit("120V") && is_unit("2000MAH") && is_unit("3X10CM"));
        assert!(!is_unit("A3305") && !is_unit("KSM150PS"));
        assert_eq!(Confidence::parse("likely"), Some(Confidence::Likely));
        assert!(Confidence::Possible < Confidence::Strong);
    }
}
