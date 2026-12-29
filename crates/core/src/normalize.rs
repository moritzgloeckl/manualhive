//! Brand and model normalization.
//!
//! Normalized keys drive dedupe ("BOSCH", "Bosch" and "Robert Bosch GmbH" are one
//! brand), the Inbox suggestions and, later, the finder and Home Assistant matching.
//! The keys are *comparison keys*, not display names.
//!
//! Brand rules ([`normalize_brand`]):
//! 1. Fold to lowercase ASCII (common Latin diacritics are folded, `ß` → `ss`).
//! 2. Apostrophes and dots join (`S.p.A.` → `spa`); every other non-alphanumeric
//!    character (`&`, `+`, `-`, `,`, …) separates words.
//! 3. Drop legal-form and filler words at the end (`GmbH`, `AG`, `Co`, `KG`, `Inc`,
//!    `Ltd`, `Corp`, `SA`, `SpA`, `BV`, `Cie`, `Group`, …) and a leading `the`.
//! 4. Apply the built-in alias table (`robert bosch` → `bosch`, `lg electronics` →
//!    `lg`, …).
//! 5. Join the remaining words without separators (`De'Longhi` == `De Longhi` ==
//!    `delonghi`).
//!
//! Model rules ([`normalize_model`]):
//! 1. Drop a leading label such as `Model:`, `Typ`, `E-Nr.`.
//! 2. Cut a production index / variant after `/` (`SMV4HCX48E/01` → `SMV4HCX48E`).
//! 3. Uppercase and remove whitespace, `-`, `.`, `_`, `/`.
//!
//! [`models_match`] compares two normalized model keys for equality. Prefix matching
//! (`SMV4HCX48E` vs `SMV4HCX48EU`) is deliberately *not* done: neighbouring models
//! often differ only in a trailing letter.

/// Legal-form and filler words stripped from the end of a brand name.
const BRAND_STOP_SUFFIXES: &[&str] = &[
    "gmbh",
    "mbh",
    "ag",
    "kg",
    "kgaa",
    "ohg",
    "se",
    "co",
    "cie",
    "company",
    "inc",
    "incorporated",
    "ltd",
    "limited",
    "llc",
    "plc",
    "corp",
    "corporation",
    "sa",
    "sas",
    "sarl",
    "srl",
    "spa",
    "bv",
    "nv",
    "ab",
    "as",
    "oy",
    "oyj",
    "pty",
    "kk",
    "group",
    "holding",
    "holdings",
    "international",
    "and",
    "und",
    "et",
];

/// Built-in aliases: normalized words (space separated) → canonical key.
/// Applied after suffix stripping. Users can add more aliases in the database.
const BRAND_ALIASES: &[(&str, &str)] = &[
    ("robert bosch", "bosch"),
    ("bosch hausgerate", "bosch"),
    ("siemens hausgerate", "siemens"),
    ("lg electronics", "lg"),
    ("samsung electronics", "samsung"),
    ("sony interactive entertainment", "sony"),
    ("hewlett packard", "hp"),
    ("hp development", "hp"),
    ("panasonic holdings", "panasonic"),
    ("philips consumer lifestyle", "philips"),
    ("koninklijke philips", "philips"),
    ("electrolux appliances", "electrolux"),
    ("aeg electrolux", "aeg"),
    ("vorwerk elektrowerke", "vorwerk"),
    ("liebherr hausgerate", "liebherr"),
    ("brother industries", "brother"),
    ("canon europa", "canon"),
];

/// Appends the lowercase-ASCII folding of `c` to `out`; separators become a space.
pub(crate) fn fold_char(c: char, out: &mut String) {
    let lower = c.to_lowercase();
    for c in lower {
        let mapped: &str = match c {
            'a'..='z' | '0'..='9' => {
                out.push(c);
                continue;
            }
            'à' | 'á' | 'â' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'ä' | 'æ' => "a",
            'ç' | 'ć' | 'č' => "c",
            'ď' | 'đ' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => "i",
            'ł' | 'ľ' | 'ĺ' => "l",
            'ñ' | 'ń' | 'ň' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ō' | 'ő' => "o",
            'ö' | 'ø' | 'œ' => "o",
            'ř' | 'ŕ' => "r",
            'ś' | 'š' | 'ş' => "s",
            'ß' => "ss",
            'ť' | 'ţ' => "t",
            'ù' | 'ú' | 'û' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
            'ü' => "u",
            'ý' | 'ÿ' => "y",
            'ž' | 'ź' | 'ż' => "z",
            // Apostrophes and dots join (De'Longhi → delonghi, S.p.A. → spa);
            // everything else separates.
            '\'' | '’' | '`' | '´' | '.' => "",
            c if c.is_alphanumeric() => {
                out.push(c);
                continue;
            }
            _ => " ",
        };
        out.push_str(mapped);
    }
}

/// Splits a brand string into folded lowercase words.
fn brand_words(input: &str) -> Vec<String> {
    let mut folded = String::with_capacity(input.len());
    for c in input.chars() {
        fold_char(c, &mut folded);
    }
    folded.split_whitespace().map(str::to_owned).collect()
}

/// The folded lowercase ASCII words of `input` (the first two steps of the
/// brand rules): what brand keys are built from. The recall matcher
/// looks for a device's brand key among runs of these words.
pub fn folded_words(input: &str) -> Vec<String> {
    brand_words(input)
}

/// Normalizes a brand name to its comparison key (see module docs).
/// Returns an empty string for input without letters or digits.
pub fn normalize_brand(input: &str) -> String {
    let mut words = brand_words(input);
    if words.len() > 1 && words[0] == "the" {
        words.remove(0);
    }
    // Strip legal forms at the end, but never the only remaining word
    // ("AG" alone stays "ag").
    while words.len() > 1
        && words
            .last()
            .is_some_and(|w| BRAND_STOP_SUFFIXES.contains(&w.as_str()))
    {
        words.pop();
    }
    let spaced = words.join(" ");
    if let Some((_, canonical)) = BRAND_ALIASES.iter().find(|(alias, _)| *alias == spaced) {
        return (*canonical).to_owned();
    }
    words.concat()
}

/// Leading labels that are not part of a model number.
const MODEL_LABELS: &[&str] = &[
    "MODEL NO", "MODEL NR", "MODELL", "MODEL", "MOD", "TYPE", "TYP", "E-NR", "E NR", "ENR", "REF",
];

/// Normalizes a model number to its comparison key (see module docs).
pub fn normalize_model(input: &str) -> String {
    let mut s = input.trim().to_uppercase();
    for label in MODEL_LABELS {
        if let Some(rest) = s.strip_prefix(label) {
            // Only a label when followed by a separator: "TYPE: X", "E-Nr. X".
            let trimmed = rest.trim_start_matches(['.', ':', ' ', '#']);
            if trimmed.len() < rest.len() && !trimmed.is_empty() {
                s = trimmed.to_owned();
                break;
            }
        }
    }
    if let Some((head, _variant)) = s.split_once('/')
        && !head.trim().is_empty()
    {
        s = head.to_owned();
    }
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '_' | '/'))
        .collect()
}

/// True when two model strings denote the same model after normalization.
/// Empty models never match.
pub fn models_match(a: &str, b: &str) -> bool {
    let (a, b) = (normalize_model(a), normalize_model(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bosch_variants_are_one_brand() {
        assert_eq!(normalize_brand("BOSCH"), "bosch");
        assert_eq!(normalize_brand("Bosch"), "bosch");
        assert_eq!(normalize_brand("Robert Bosch GmbH"), "bosch");
        assert_eq!(
            normalize_brand("BOSCH"),
            normalize_brand("Robert Bosch GmbH")
        );
        assert_eq!(normalize_brand("  robert   bosch "), "bosch");
        assert_eq!(normalize_brand("Bosch Hausgeräte GmbH"), "bosch");
    }

    #[test]
    fn legal_forms_and_punctuation() {
        assert_eq!(normalize_brand("Miele & Cie. KG"), "miele");
        assert_eq!(normalize_brand("De'Longhi"), "delonghi");
        assert_eq!(normalize_brand("De Longhi S.p.A."), "delonghi");
        assert_eq!(normalize_brand("DeLonghi"), "delonghi");
        assert_eq!(normalize_brand("Black+Decker"), "blackdecker");
        assert_eq!(normalize_brand("BLACK & DECKER Inc."), "blackdecker");
        assert_eq!(normalize_brand("LG Electronics Inc."), "lg");
        assert_eq!(normalize_brand("Samsung Electronics Co., Ltd."), "samsung");
        assert_eq!(normalize_brand("The Coleman Company"), "coleman");
        assert_eq!(normalize_brand("Kärcher"), "karcher");
        assert_eq!(
            normalize_brand("Gaggenau Hausgeräte GmbH"),
            "gaggenauhausgerate"
        );
    }

    #[test]
    fn degenerate_brands() {
        assert_eq!(normalize_brand(""), "");
        assert_eq!(normalize_brand(" -- "), "");
        assert_eq!(normalize_brand("AG"), "ag");
        assert_eq!(normalize_brand("A.O. Smith"), "aosmith");
    }

    #[test]
    fn model_normalization() {
        assert_eq!(normalize_model("SMV4HCX48E/01"), "SMV4HCX48E");
        assert_eq!(normalize_model("smv4hcx48e"), "SMV4HCX48E");
        assert_eq!(normalize_model(" SMV 4HCX-48E "), "SMV4HCX48E");
        assert_eq!(normalize_model("E-Nr. SMV4HCX48E/01"), "SMV4HCX48E");
        assert_eq!(normalize_model("Model: WM14N2G1"), "WM14N2G1");
        assert_eq!(normalize_model("Typ KG39EAICA"), "KG39EAICA");
        assert_eq!(normalize_model("TYPE1234"), "TYPE1234");
        assert_eq!(normalize_model("/01"), "01");
        assert_eq!(normalize_model(""), "");
    }

    #[test]
    fn model_matching() {
        assert!(models_match("smv4hcx48e", "SMV4HCX48E/01"));
        assert!(models_match("SMV4HCX48E/01", "SMV4HCX48E/02"));
        assert!(!models_match("SMV4HCX48E", "SMV4HCX48EU"));
        assert!(!models_match("", ""));
        assert!(!models_match(" / ", "-"));
    }
}
