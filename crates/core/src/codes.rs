//! Error/status code extraction and normalization.
//!
//! Appliances show short codes such as `E24`, `F-03`, `Err 5` or `H1`; the
//! manual explains them in a table. [`extract_codes`] finds code-shaped
//! tokens in page text, [`normalize_code`] turns a code (as printed, as OCR
//! read it, or as a user typed it) into a canonical comparison key, and
//! [`query_code_key`] decides whether a *search query token* should be
//! looked up as a code at all.
//!
//! # Normalization ([`normalize_code`])
//!
//! 1. Keep ASCII letters and digits only (separators like ` `, `-`, `:`,
//!    `.`, `/` are dropped): `F-05`, `F 05`, `F:05` → `F05`.
//! 2. `ERROR`, `FEHLER` and `ERR` prefixes (any case) become `ERR`
//!    (`Err 5`, `ERR-5`, `Error 5`, `error5`, `Fehler 5` → `ERR5`).
//! 3. Otherwise split into a *letter prefix* and a *number part*. The first
//!    character always belongs to the prefix. The prefix continues with
//!    letters that are not OCR-confusable with a digit; the number part
//!    starts at the first digit or confusable character. Confusables: `O o`→0,
//!    `S s`→5, `I i l`→1, `B b`→8, `Z z`→2 (lowercase `l` only — an
//!    uppercase `L` does not look like a 1). So `FOS` → `F` + `OS`, `HI` →
//!    `H` + `I`.
//! 4. Fold the number part (confusables → digits), drop its leading zeros
//!    keeping at least one digit (displays and manuals disagree on zero
//!    padding, `E05` vs `E5`), and uppercase the prefix. Only when the prefix
//!    has 1–3 letters and the number part has 1–4 characters is the result a
//!    code key; otherwise the input is not code-shaped and the result is just
//!    rule 1 uppercased (no folding).
//!
//! 5. Otherwise, a *two-part code* (two letter-prefix + digits parts, each
//!    prefix 1–2 letters, each number 1–2 real digits, different prefixes,
//!    neither a listed word: `F5 E1`, `F05-E01`, `F5E1`) is keyed as both
//!    parts in turn without leading zeros: `F5E1`.
//!
//! So `F05`, `F-05`, `FOS`, `FO5`, `F0S`, `f-o5` and `F5` all become `F5`;
//! `E05`/`E5` → `E5`, `ERR05`/`Err 5` → `ERR5`, `E0`/`E00` → `E0`;
//! `F.28`/`F28` → `F28`; `F5 E1`/`F5E1`/`F05 E01` → `F5E1`.
//!
//! Folding is deliberately one-sided: letters are never turned into
//! digits inside the prefix and digits are never turned into letters, so the
//! function is deterministic and the same for indexing and querying. The
//! price is that codes differing only by a confusable or by zero padding
//! (`ZB12`/`Z812`, `E5`/`E05`) share a key — acceptable for lookup, as OCR
//! cannot tell them apart either; results still show the printed code.
//!
//! **Prefix split vs. key.** The key's prefix/number split is a function of
//! the characters alone and ignores how the extractor split a candidate:
//! a prefix that contains a confusable letter is keyed as if that letter were
//! a digit. `ECO 2` (extracted with prefix `ECO`) is keyed `EC2`, the same
//! as `EC 2` and `EC02`; `SB 12` is keyed `S812`, the same as `S812`. Both
//! the index and queries go through the same function, so a user typing what
//! is printed always finds it; only such look-alike pairs conflate.
//!
//! # Query tokens ([`query_code_key`])
//!
//! [`normalize_code`] folds any short word (`to` → `T0`, `es` → `E5`), so
//! search must not run it on every query token. [`query_code_key`] returns a
//! key only for tokens that look like a code:
//!
//! * the token contains a real digit (`e24`, `F-05`, `err5`, `E 05`), is
//!   prefix-first, has at most [`MAX_CODE_DIGITS`] number characters, and its
//!   leading letters are not a stop word or technical designation (see the
//!   extraction rules below: `to5`, `IP44`, `co2`, `230V` → `None`); or
//! * it has no digit but is written in capitals, consists of one known code
//!   prefix letter (`E F H U C`) followed by 1–3 confusables, and is not a
//!   word (`FOS` → `F5`, `EO` → `E0`; `SOS`, `ES`, `HI`, `CO` → `None`).
//!
//! A dot directly after the leading letters and before a digit counts as a
//! separator (`F.28` → `F28`; not in `V1.2` or `PM2.5`, and not in the dotted
//! designations `H.264`, `M.2` or an appendix section `A.1`). A two-part code
//! (rule 5 above) written with at most one separator, between its parts, is
//! a code too (`F5 E1`, `F5E1`, `f5e1` → `F5E1`), so a code typed with or
//! without its separator finds the same pages.
//!
//! Punctuation around the token (`. , ; : ? ! ( ) [ ] { }`, quotes, spaces)
//! is stripped first: `E24.`, `(E24)`, `"F05",` and `E24:` are codes.
//! Lowercase or mixed-case words without a digit (`es`, `to`, `so`, `no`,
//! `errors`, `Fos`) are never code keys. Every code the extractor reports
//! satisfies `query_code_key(raw) == Some(normalized)`.
//!
//! # Display codes
//!
//! Codes without a letter-prefix + number shape (`dE`, `UE`, `OE`, `4C`, a
//! lone `L` on a hob) look like words or nothing, so [`extract_codes`] never
//! reports them from running text. [`display_code_key`] keys them (in
//! capitals without look-alike folding: `dE` → `DE`, `dB` → `DB`, never `D8`) where something else says "code": the
//! rows of an error-code table (code cards), an explicit code lookup
//! ([`lookup_code_key`], any letter case) and a search word written like a
//! display code ([`query_display_code_key`]: `dE`, `LE`, `4C`, `L`; not
//! `de`, `le`, `Le`, `A`, `I`).
//!
//! # Extraction rules ([`extract_codes`])
//!
//! A candidate starts at a word boundary (the previous character is not a
//! letter or digit) and is either
//!
//! * **prefix + number**: 1–3 *uppercase* ASCII letters, optionally one
//!   separator (space, `-`, `:`, en dash, or a dot directly followed by a
//!   digit: `F.28`, `S.42`), then a number part of 1–3
//!   characters made of digits and confusables (see above) that contains at
//!   least one real digit (`E2`, `E24`, `F-03`, `H1`, `FO5`); or
//! * **error word + number**: `Err`, `Error` or `Fehler` (capitalized, all
//!   caps or lowercase), optional separator, number part as above (`Err 5`,
//!   `ERR:05`, `Error 5`, `Error5`, `Fehler 3`).
//!
//! and ends at a word boundary: the next character is not a letter or digit,
//! not `%`/`°`, and not a decimal point/comma followed by a digit. The
//! following are **not** codes:
//!
//! * Digit-first tokens such as units and values: `230V`, `50Hz`, `10A`,
//!   `2 kg`, `1200 rpm` (they never match the prefix-first shape).
//! * Lowercase or mixed-case words (`on`, `Nr 5`, `p 12`): prefixes must be
//!   uppercase (except the error words).
//! * Tokens without a real digit, so ordinary words are never codes even
//!   though letters like `O`/`S` fold to digits: `ON`, `TO`, `SOS`, `IS`.
//! * Common short words used as a prefix, mostly from all-caps text
//!   (`TO 5`, `ON 2`, `AND 3`, `DIN 4`): see `STOP_PREFIXES`.
//! * Prefixes of technical designations: protection classes `IP44`/`IPX4`,
//!   pipe/pressure ratings `DN 15`/`PN 10`, battery types `LR6`/`CR2`,
//!   `MP3`/`MP4`, `USB 3`, calendar weeks `KW 12`, `LED 3`, channels `CH 1`,
//!   `PC 2`: see `TECH_PREFIXES`.
//! * Screw sizes: `M` + number followed by `x`/`×` or next to a screw word
//!   (`M6 x 20`, `M8 Schraube`, `screw M4`, `M5 mm`; see `SCREW_WORDS`);
//!   Torx sizes `T` + number next to `Torx` (`Torx T20`). A bare `M6` or
//!   `T20` is a code.
//! * Numbers longer than 3 digits (`WM-1000`, `EN 60335`, `ISO 9001`,
//!   postcodes): model numbers and standards, not display codes.
//! * Decimals and versions: `PM2.5`, `V1.2`.
//! * Page references `S. 12`, `S 12`, `p. 5`, `Seite 3`, `page 7`: a dot
//!   followed by a space is not a separator, an `S` followed by a space is a
//!   page reference (`S12`, `S-12` and `S.12` stay codes), lowercase/long
//!   prefixes fail.
//! * Paper sizes: `A3`–`A6` are never codes unless the previous word is a
//!   code keyword (`Error A4`, `Fehler A3`, `code A5`; see `CODE_KEYWORDS`);
//!   the other DIN sizes `A0`–`A10`, `B0`–`B10`, `C0`–`C10` are not codes
//!   when a paper word (`paper`, `Papier`, `format`, `DIN`, `mm`, …; see
//!   `PAPER_WORDS`) is among the two words before or after.
//!
//! A code with an all-digit number followed by one separator and a second
//! code of a different prefix (both parts in capitals, see rule 5 of the
//! normalization) is also reported as a **two-part code**, before its parts:
//! `F5 E1` gives `F5 E1`, `F5` and `E1` (keys `F5E1`, `F5`, `E1`). The same
//! shape in one run (`F5E1`) gives the two-part code only. A list of codes
//! is not a two-part code: when another code part stands directly before or
//! after the pair (one separator apart: `E1 F2 E3`), only the single codes
//! are reported, never `E1F2` or `F2E3`. A dotted abbreviation (`ABB.3`,
//! `TAB.2`, `KAP.4`, `VOL.2`, `PP.12`), a dotted designation (`H.264`,
//! `M.2`) and an appendix section (`A.1`) are not codes.
//!
//! Each normalized code is reported once per text (first occurrence wins).
//!
//! # Rule changes
//!
//! Stored codes are derived from page text. When these rules or the key
//! format change, bump [`CODE_RULES_VERSION`]: the ingest pipeline then
//! re-extracts the codes of every stored page at startup.

/// Version of the extraction rules and key format (see "Rule changes").
pub const CODE_RULES_VERSION: u32 = 4;

/// Characters that OCR confuses with digits, and the digit they fold to.
fn fold_digit(c: char) -> Option<char> {
    match c {
        '0'..='9' => Some(c),
        'O' | 'o' => Some('0'),
        'S' | 's' => Some('5'),
        'I' | 'i' | 'l' => Some('1'),
        'B' | 'b' => Some('8'),
        'Z' | 'z' => Some('2'),
        _ => None,
    }
}

fn is_confusable(c: char) -> bool {
    !c.is_ascii_digit() && fold_digit(c).is_some()
}

/// Longest number part of a canonical code key.
const MAX_KEY_DIGITS: usize = 4;
/// Longest number part of an extracted code.
const MAX_CODE_DIGITS: usize = 3;
/// Longest letter prefix.
const MAX_PREFIX: usize = 3;
/// Most codes reported for one text (hostile input).
pub const MAX_CODES_PER_TEXT: usize = 1000;

/// Folds a number part to digits; `None` when a character is neither a
/// digit nor a confusable.
fn fold_number(s: &str) -> Option<String> {
    s.chars().map(fold_digit).collect()
}

/// Error words keyed as `ERR` (uppercase, longest first).
const ERR_KEY_WORDS: &[&str] = &["FEHLER", "ERROR", "ERR"];

/// A code-shaped input split as described in the module docs.
struct CodeParts<'a> {
    /// Uppercase prefix (`ERR` for the error words).
    prefix: String,
    /// The number part as written (digits and confusables).
    number: &'a str,
    /// The folded number part without leading zeros.
    digits: String,
}

/// Splits `alnum` (ASCII letters and digits only) into a code; `None` when
/// it is not code-shaped.
fn split_code(alnum: &str) -> Option<CodeParts<'_>> {
    let first = alnum.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let upper = alnum.to_ascii_uppercase();
    let (prefix, number) = match ERR_KEY_WORDS
        .iter()
        .find(|w| upper.starts_with(**w) && alnum.len() > w.len())
    {
        Some(w) => ("ERR".to_owned(), &alnum[w.len()..]),
        None => {
            let split = alnum
                .char_indices()
                .skip(1)
                .find(|&(_, c)| !c.is_ascii_alphabetic() || is_confusable(c))
                .map_or(alnum.len(), |(i, _)| i);
            (upper[..split].to_owned(), &alnum[split..])
        }
    };
    if prefix.len() > MAX_PREFIX || number.is_empty() || number.len() > MAX_KEY_DIGITS {
        return None;
    }
    let folded = fold_number(number)?;
    let trimmed = folded.trim_start_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed }.to_owned();
    Some(CodeParts {
        prefix,
        number,
        digits,
    })
}

/// Canonical comparison key of an error/status code (see the module docs).
pub fn normalize_code(input: &str) -> String {
    let alnum: String = input.chars().filter(char::is_ascii_alphanumeric).collect();
    match split_code(&alnum) {
        Some(p) => p.prefix + &p.digits,
        None => two_part_key(&alnum).unwrap_or_else(|| alnum.to_ascii_uppercase()),
    }
}

/// Longest prefix of each part of a two-part code (`F5 E1`).
const MAX_PART_PREFIX: usize = 2;
/// Longest number of each part of a two-part code.
const MAX_PART_DIGITS: usize = 2;

/// The parts of a two-part code (`F5 E1`, `F5E1`, `f05-e01`): two
/// letter-prefix + digits parts, each prefix of 1–2 letters and each number
/// of 1–2 real digits (no look-alike folding), with different prefixes. Takes
/// letters and digits only. Returns the two `(prefix, number)` pairs as
/// written.
fn two_part(alnum: &str) -> Option<[(&str, &str); 2]> {
    let b = alnum.as_bytes();
    let mut i = 0;
    let mut parts = [("", ""); 2];
    for part in &mut parts {
        let p0 = i;
        while i < b.len() && b[i].is_ascii_alphabetic() {
            i += 1;
        }
        let d0 = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let (prefix, number) = (&alnum[p0..d0], &alnum[d0..i]);
        if !(1..=MAX_PART_PREFIX).contains(&prefix.len())
            || !(1..=MAX_PART_DIGITS).contains(&number.len())
        {
            return None;
        }
        *part = (prefix, number);
    }
    let listed = |p: &str| {
        let p = p.to_ascii_uppercase();
        STOP_PREFIXES.contains(&p.as_str()) || TECH_PREFIXES.contains(&p.as_str())
    };
    (i == b.len()
        && !parts[0].0.eq_ignore_ascii_case(parts[1].0)
        && !listed(parts[0].0)
        && !listed(parts[1].0)
        && !TOKEN_BLOCKLIST.contains(&alnum.to_ascii_uppercase().as_str()))
    .then_some(parts)
}

/// The keys of the two parts of a two-part code (`F05 E01` → `F5`, `E1`),
/// `None` for any other code.
pub fn two_part_code_parts(code: &str) -> Option<[String; 2]> {
    let alnum: String = code.chars().filter(char::is_ascii_alphanumeric).collect();
    if split_code(&alnum).is_some() {
        return None;
    }
    let [(p1, n1), (p2, n2)] = two_part(&alnum)?;
    Some([
        normalize_code(&format!("{p1}{n1}")),
        normalize_code(&format!("{p2}{n2}")),
    ])
}

/// The key of a two-part code: each part uppercased without leading zeros
/// (`F05 E01` → `F5E1`).
fn two_part_key(alnum: &str) -> Option<String> {
    let parts = two_part(alnum)?;
    let mut key = String::new();
    for (prefix, number) in parts {
        let trimmed = number.trim_start_matches('0');
        key.push_str(&prefix.to_ascii_uppercase());
        key.push_str(if trimmed.is_empty() { "0" } else { trimmed });
    }
    Some(key)
}

/// The key of a short *display code* as an appliance shows it, without the
/// letter-prefix + number shape of [`extract_codes`]: `dE`, `UE`, `OE`,
/// `4C`, `5E`, `L` (one or two ASCII letters and digits, at least one
/// letter; with a digit, the digit first: `E5` is an ordinary code). Such
/// codes cannot be told from words by their shape alone (`dE`/`de`,
/// `LE`/`le`), so they are only taken where something else says "code": a
/// row of an error-code table (code cards, see
/// `manualhive_ingest::codecards`), an explicit code lookup
/// ([`lookup_code_key`], any letter case) or a search word written like a
/// code ([`query_display_code_key`]). The key is the token in capitals,
/// without look-alike folding (`dE` → `DE`, `dB` → `DB`, `CO` → `CO`; never
/// `D8` or `C0`, which are ordinary codes).
pub fn display_code_key(token: &str) -> Option<String> {
    let t = token.trim_matches(is_query_punctuation);
    let b = t.as_bytes();
    ((1..=2).contains(&b.len())
        && b.iter().all(u8::is_ascii_alphanumeric)
        && b.iter().any(u8::is_ascii_alphabetic)
        && (b.iter().all(u8::is_ascii_alphabetic) || b[0].is_ascii_digit()))
    .then(|| t.to_ascii_uppercase())
}

/// Unit symbols written like a display code (`dB`, `GB`, `kW`), never
/// searched or read from a table row as one ([`query_display_code_key`]).
const UNIT_WORDS: &[&str] = &[
    "dB", "kB", "KB", "MB", "GB", "TB", "kW", "kV", "kA", "mA", "mV", "mW", "Hz",
];

/// The key a code card is stored and looked up under: a short display code
/// that is not an ordinary code (`dE`, `dB`, `CO`, `UE`) keeps its letters
/// ([`display_code_key`], no look-alike folding, so `dB` is never `D8`);
/// every other code is [`normalize_code`] (`F05-E01` → `F5E1`, `EO` →
/// `E0`).
pub fn card_code_key(code: &str) -> String {
    match display_code_key(code) {
        Some(key) if query_code_key(code).is_none() => key,
        _ => normalize_code(code),
    }
}

/// Single capital letters that are English words, never searched as a
/// display code ([`query_display_code_key`]).
const QUERY_LETTER_WORDS: &[&str] = &["A", "I"];

/// The display-code key of a token written the way a display code is
/// printed and not as a word (see [`display_code_key`]): every letter a
/// capital (`UE`, `LE`, `4C`, `L`), or a lowercase letter followed by a
/// capital (`dE`, `tE`). Words in lowercase (`de`, `le`, `u`) or
/// capitalized (`Le`, `De`, `Sd`) are not, nor `A` and `I`, nor unit
/// symbols (`dB`, `GB`, `kW`: `UNIT_WORDS`), nor anything
/// [`query_code_key`] already reads as a code. Used for search words and
/// for the first cell of an error-code table row.
pub fn query_display_code_key(token: &str) -> Option<String> {
    let t = token.trim_matches(is_query_punctuation);
    let key = display_code_key(t)?;
    if query_code_key(t).is_some() || QUERY_LETTER_WORDS.contains(&t) || UNIT_WORDS.contains(&t) {
        return None;
    }
    let letters: Vec<char> = t.chars().filter(char::is_ascii_alphabetic).collect();
    let caps = letters.iter().all(char::is_ascii_uppercase);
    let low_then_caps = letters.len() >= 2
        && letters[0].is_ascii_lowercase()
        && letters[1..].iter().all(char::is_ascii_uppercase);
    (caps || low_then_caps).then_some(key)
}

/// The key to look up for an explicit code lookup (the code index, the
/// keypad, assistants): [`query_code_key`], else a short display code in any
/// letter case ([`display_code_key`]: `de` finds `dE`). Matching stays
/// exact on the key, so a word looked up this way only finds pages and cards
/// that carry it as a code.
pub fn lookup_code_key(query: &str) -> Option<String> {
    query_code_key(query).or_else(|| display_code_key(query))
}

/// Prefix letters that make a digitless capitalized query token such as
/// `FOS` a code (see [`query_code_key`]).
const QUERY_CONFUSABLE_PREFIXES: &[&str] = &["C", "E", "F", "H", "U"];

/// Capitalized words that [`query_code_key`] never folds into a code.
const QUERY_WORDS: &[&str] = &["CI", "CO", "COS", "EBB", "HI", "HIS", "US"];

/// Punctuation that [`query_code_key`] strips from both ends of a token
/// (`E24.`, `(E24)`, `"F05",`, `E24:`), as are spaces.
fn is_query_punctuation(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '?'
                | '!'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '\u{2018}'
                | '\u{2019}'
                | '\u{201c}'
                | '\u{201d}'
                | '\u{ab}'
                | '\u{bb}'
        )
}

/// The code key to look up for a search query token (or a short phrase such
/// as `Err 5`), or `None` when the token is not code-shaped and must not be
/// searched as a code (see "Query tokens" in the module docs). Punctuation
/// around the token is ignored (`E24.`, `(E24)`, `E24?` are `E24`).
pub fn query_code_key(token: &str) -> Option<String> {
    let token = token.trim_matches(is_query_punctuation);
    // A dot right after the letters (`F.28`) is a separator, as printed;
    // nowhere else (`V1.2`, `PM2.5` stay what they are).
    let letters_end = token
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(token.len());
    let dotted = letters_end > 0
        && token[letters_end..].starts_with('.')
        && token[letters_end + 1..].starts_with(|c: char| c.is_ascii_digit());
    if dotted && dotted_designation(&token[..letters_end], &token[letters_end + 1..]) {
        return None;
    }
    let undotted;
    let token = if dotted {
        undotted = format!("{}{}", &token[..letters_end], &token[letters_end + 1..]);
        undotted.as_str()
    } else {
        token
    };
    if !token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || is_separator(c))
    {
        return None;
    }
    let alnum: String = token.chars().filter(char::is_ascii_alphanumeric).collect();
    let upper = alnum.to_ascii_uppercase();
    let Some(parts) = split_code(&alnum) else {
        // `F5 E1`, `F5E1`: at most one separator, between the two parts.
        let separators = token.chars().filter(|&c| is_separator(c)).count();
        let split_ok = separators == 0
            || (separators == 1
                && two_part(&alnum).is_some_and(|[(p, n), _]| {
                    token[p.len() + n.len()..].starts_with(is_separator)
                }));
        return split_ok.then(|| two_part_key(&alnum)).flatten();
    };
    let letters = upper
        .find(|c: char| c.is_ascii_digit())
        .map_or(upper.as_str(), |d| &upper[..d]);
    let listed = |w: &str| STOP_PREFIXES.contains(&w) || TECH_PREFIXES.contains(&w);
    if listed(letters)
        || listed(&parts.prefix)
        || listed(&upper)
        || TOKEN_BLOCKLIST.contains(&upper.as_str())
        || parts.number.len() > MAX_CODE_DIGITS
    {
        return None;
    }
    let has_digit = parts.number.chars().any(|c| c.is_ascii_digit());
    let confusable_code = || {
        alnum == upper
            && QUERY_CONFUSABLE_PREFIXES.contains(&parts.prefix.as_str())
            && !QUERY_WORDS.contains(&upper.as_str())
    };
    (has_digit || confusable_code()).then(|| parts.prefix + &parts.digits)
}

/// A code found in a text: as printed, and its [`normalize_code`] key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCode {
    pub raw: String,
    pub normalized: String,
}

/// Short words that are never a code prefix (mostly prepositions, articles
/// and abbreviations seen in all-caps text, EN/DE/FR/IT/ES/NL).
pub const STOP_PREFIXES: &[&str] = &[
    "AB", "ALL", "AM", "AN", "AND", "ANY", "ART", "AS", "AT", "AU", "AUF", "AUS", "BEI", "BIS",
    "BY", "CA", "DA", "DAS", "DE", "DEL", "DEM", "DEN", "DER", "DES", "DIE", "DIN", "DO", "DU",
    "EIN", "EL", "EN", "ES", "ET", "FAX", "FIG", "FOR", "GO", "IF", "IL", "IM", "IN", "IS", "IT",
    "LA", "LE", "LES", "MAX", "ME", "MIN", "MIT", "MY", "NE", "NO", "NOT", "NR", "OF", "OK", "ON",
    "ONE", "OR", "PER", "REF", "SEC", "SET", "SO", "TEL", "THE", "TO", "TWO", "UN", "UND", "UP",
    "US", "VIA", "VOM", "VON", "WE", "ZU", "ZUM", "ZUR",
];

/// Abbreviations followed by a dot and a number that are not codes
/// (`ABB.3` figure, `TAB.2` table, `KAP.4` chapter, `VOL.2`, `PP.12`).
const DOTTED_ABBREVIATIONS: &[&str] = &["ABB", "BD", "KAP", "PAG", "PG", "PP", "TAB", "VOL"];

/// Dotted designations that are not codes (video codecs, the SSD slot).
const DOTTED_DESIGNATIONS: &[&str] = &["H.261", "H.262", "H.263", "H.264", "H.265", "H.266", "M.2"];

/// Whether `prefix` + `.` + `number` is a dotted designation, not a code:
/// one of [`DOTTED_DESIGNATIONS`] (`H.264`, `M.2`) or an appendix section
/// (`A.1`, `A.12`; any case).
fn dotted_designation(prefix: &str, number: &str) -> bool {
    let prefix = prefix.to_ascii_uppercase();
    prefix == "A"
        || DOTTED_DESIGNATIONS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&format!("{prefix}.{number}")))
}

/// Prefixes of technical designations that look like codes.
const TECH_PREFIXES: &[&str] = &[
    "CH", "CR", "DN", "DVB", "IP", "IPX", "KW", "LED", "LR", "MP", "PC", "PM", "PN", "SR", "USB",
];

/// Words next to an `M6`-style token that make it a screw size (lowercase,
/// punctuation trimmed).
const SCREW_WORDS: &[&str] = &[
    "bolt",
    "bolts",
    "dübel",
    "gewinde",
    "mm",
    "mutter",
    "muttern",
    "nut",
    "nuts",
    "schraube",
    "schrauben",
    "screw",
    "screws",
    "thread",
    "vis",
];

/// Error words that start a code (`Err 5`, `Error5`, `Fehler 3`), longest
/// first within each spelling.
const ERR_WORDS: &[&str] = &[
    "Fehler", "FEHLER", "fehler", "Error", "ERROR", "error", "Err", "ERR", "err",
];

/// Whole tokens that are never codes (chemistry).
const TOKEN_BLOCKLIST: &[&str] = &["CO2", "H2O", "H2O2", "NO2", "O2", "SO2"];

/// Words that mark the next token as a code (lowercase, punctuation
/// trimmed).
const CODE_KEYWORDS: &[&str] = &[
    "alarm",
    "anzeige",
    "code",
    "codes",
    "codice",
    "código",
    "defaut",
    "défaut",
    "display",
    "err",
    "erreur",
    "error",
    "errore",
    "fault",
    "fehler",
    "fehlercode",
    "fout",
    "foutcode",
    "guasto",
    "meldung",
    "storing",
    "stoerung",
    "störung",
];

/// Whether `text` has a word that says it is about error codes (`error`,
/// `codes`, `fault`, `Fehler`, `Störung`, `erreur`, …; not `display`, which
/// control-panel legends say too): a page with a table of display codes
/// (`dE`, `4C`) says so.
pub fn has_error_code_keyword(text: &str) -> bool {
    words(text).any(|w| ERROR_CODE_WORDS.contains(&w.as_str()))
}

/// Words of [`has_error_code_keyword`] (lowercase, punctuation trimmed).
const ERROR_CODE_WORDS: &[&str] = &[
    "alarm",
    "alarms",
    "code",
    "codes",
    "codice",
    "codici",
    "código",
    "códigos",
    "defaut",
    "defauts",
    "défaut",
    "défauts",
    "erreur",
    "erreurs",
    "error",
    "errore",
    "errori",
    "errors",
    "fault",
    "faults",
    "fehler",
    "fehlercode",
    "fehlercodes",
    "fehlermeldung",
    "fehlermeldungen",
    "fout",
    "foutcode",
    "foutcodes",
    "foutmelding",
    "foutmeldingen",
    "guasti",
    "guasto",
    "storing",
    "storingen",
    "stoerung",
    "störung",
    "störungen",
];

/// Words that mark a nearby `A4`-style token as a paper size (lowercase,
/// punctuation trimmed).
const PAPER_WORDS: &[&str] = &[
    "blatt",
    "carta",
    "din",
    "envelope",
    "enveloppe",
    "feuille",
    "feuilles",
    "format",
    "formato",
    "formats",
    "hochformat",
    "kuvert",
    "landscape",
    "mm",
    "paper",
    "papel",
    "papier",
    "portrait",
    "querformat",
    "sheet",
    "sheets",
    "size",
    "umschlag",
];

/// Paper sizes that are never codes without a code keyword before them.
const COMMON_PAPER: &[&str] = &["A3", "A4", "A5", "A6"];

fn is_separator(c: char) -> bool {
    matches!(c, ' ' | '-' | ':' | '\u{2013}' | '\u{a0}')
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Trimmed, lowercased words of `s` (punctuation at the ends removed).
fn words(s: &str) -> impl DoubleEndedIterator<Item = String> + '_ {
    s.split_whitespace().map(|w| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    })
}

/// Whether `number` (1–3 chars) is a valid number part of an extracted code.
fn valid_number(number: &str) -> bool {
    (1..=MAX_CODE_DIGITS).contains(&number.chars().count())
        && number.chars().any(|c| c.is_ascii_digit())
        && number.chars().all(|c| fold_digit(c).is_some())
}

fn valid_prefix(prefix: &str) -> bool {
    (1..=MAX_PREFIX).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_uppercase())
}

fn is_err(prefix: &str) -> bool {
    ERR_WORDS.contains(&prefix)
}

/// Checks a `(prefix, number)` split of a candidate.
fn accept_split(prefix: &str, number: &str) -> bool {
    if !valid_number(number) {
        return false;
    }
    if is_err(prefix) {
        return true;
    }
    valid_prefix(prefix) && !STOP_PREFIXES.contains(&prefix) && !TECH_PREFIXES.contains(&prefix)
}

/// Screw and Torx size rule (see module docs): `M6 x 20`, `M8 Schraube`,
/// `Torx T20`.
fn is_tool_size(prefix: &str, before: &str, after: &str) -> bool {
    let prev = words(before).next_back();
    let next = words(after).next();
    let near = |list: &[&str]| {
        prev.as_deref().is_some_and(|w| list.contains(&w))
            || next.as_deref().is_some_and(|w| list.contains(&w))
    };
    match prefix {
        "M" => {
            let mut rest = after.trim_start().chars();
            let times = matches!(rest.next(), Some('x' | 'X' | '×'))
                && !rest.next().is_some_and(char::is_alphabetic);
            times || near(SCREW_WORDS)
        }
        "T" | "TX" => near(&["torx"]),
        _ => false,
    }
}

/// Paper-size rule (see module docs). `before`/`after` are the texts around
/// the candidate.
fn is_paper_size(prefix: &str, number: &str, before: &str, after: &str) -> bool {
    if !matches!(prefix, "A" | "B" | "C") || !number.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if number.parse::<u32>().map_or(true, |n| n > 10) {
        return false;
    }
    let prev: Vec<String> = words(before).rev().take(2).collect();
    if prev
        .first()
        .is_some_and(|w| CODE_KEYWORDS.contains(&w.as_str()))
    {
        return false;
    }
    let size = format!("{prefix}{number}");
    if COMMON_PAPER.contains(&size.as_str()) {
        return true;
    }
    prev.iter()
        .map(String::as_str)
        .chain(
            words(after)
                .take(2)
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str),
        )
        .any(|w| PAPER_WORDS.contains(&w))
}

/// Whether `run` (ASCII letters and digits) has the shape of one code part:
/// 1–3 capitals, then 1–3 digits (`E3`, `F12`).
fn code_like(run: &str) -> bool {
    let letters = run.bytes().take_while(u8::is_ascii_uppercase).count();
    let digits = &run[letters..];
    (1..=MAX_PREFIX).contains(&letters)
        && (1..=MAX_CODE_DIGITS).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Finds error/status codes in `text` (see the module docs for the rules).
pub fn extract_codes(text: &str) -> Vec<FoundCode> {
    let mut out: Vec<FoundCode> = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let byte = |i: usize| chars.get(i).map_or(text.len(), |&(b, _)| b);
    // End (exclusive char index) of the ASCII alphanumeric run starting at `i`.
    let run_end = |i: usize| {
        let mut j = i;
        while at(j).is_some_and(|c| c.is_ascii_alphanumeric()) {
            j += 1;
        }
        j
    };
    // Whether a code may end before char index `end` (see the module docs).
    let boundary_at = |end: usize| match at(end) {
        None => true,
        Some(n) if is_word_char(n) || n == '%' || n == '°' => false,
        Some('.' | ',') => !at(end + 1).is_some_and(|c| c.is_ascii_digit()),
        Some(_) => true,
    };
    // End of a two-part code (`F5 E1`, `F5E1`) that starts at `start` and
    // whose first part ends at `end` (`end == start` when the whole run is
    // looked at), see [`two_part`]: capitals only, one separator at most.
    let two_part_end = |start: usize, end: usize| -> Option<usize> {
        let end2 = if end == start {
            run_end(start)
        } else if at(end).is_some_and(is_separator) && run_end(start) == end {
            run_end(end + 1)
        } else {
            return None;
        };
        let raw = &text[byte(start)..byte(end2)];
        let alnum: String = raw.chars().filter(char::is_ascii_alphanumeric).collect();
        let capitals = |parts: [(&str, &str); 2]| {
            parts
                .iter()
                .all(|(p, _)| p.bytes().all(|b| b.is_ascii_uppercase()))
        };
        // A list of codes (`E1 F2 E3`) is not a two-part code: no code
        // directly before or after it (one separator apart).
        let code_before = start >= 2 && at(start - 1).is_some_and(is_separator) && {
            let mut s0 = start - 1;
            while s0 > 0 && at(s0 - 1).is_some_and(|c| c.is_ascii_alphanumeric()) {
                s0 -= 1;
            }
            (s0 == 0 || !at(s0 - 1).is_some_and(is_word_char))
                && code_like(&text[byte(s0)..byte(start - 1)])
        };
        let code_after = at(end2).is_some_and(is_separator) && {
            let e = run_end(end2 + 1);
            !at(e).is_some_and(is_word_char) && code_like(&text[byte(end2 + 1)..byte(e)])
        };
        (two_part(&alnum).is_some_and(capitals) && boundary_at(end2) && !code_before && !code_after)
            .then_some(end2)
    };
    let push = |out: &mut Vec<FoundCode>, raw: &str| {
        let normalized = normalize_code(raw);
        if out.len() < MAX_CODES_PER_TEXT && !out.iter().any(|f| f.normalized == normalized) {
            out.push(FoundCode {
                raw: raw.to_owned(),
                normalized,
            });
        }
    };
    let mut i = 0;
    while i < chars.len() && out.len() < MAX_CODES_PER_TEXT {
        let c = chars[i].1;
        let boundary_before = i == 0 || !is_word_char(chars[i - 1].1);
        if !c.is_ascii_alphabetic() || !boundary_before {
            i += 1;
            continue;
        }
        let end1 = run_end(i);
        let run1 = &text[byte(i)..byte(end1)];
        // (prefix, number, end char index) of the candidate.
        let mut found: Option<(&str, &str, usize)> = None;
        // `F.28`: a dot between capitals and a digit, no space after it.
        let dotted = at(end1) == Some('.')
            && at(end1 + 1).is_some_and(|c| c.is_ascii_digit())
            && !DOTTED_ABBREVIATIONS.contains(&run1)
            && !dotted_designation(run1, &text[byte(end1 + 1)..byte(run_end(end1 + 1))]);
        if run1.bytes().all(|b| b.is_ascii_alphabetic())
            && (at(end1).is_some_and(is_separator) || dotted)
            && at(end1 + 1).is_some_and(|c| c.is_ascii_alphanumeric())
        {
            let end2 = run_end(end1 + 1);
            let number = &text[byte(end1 + 1)..byte(end2)];
            // `S 12` is a page reference ("Seite 12"); `S12`/`S-12` are codes.
            let page_ref = run1 == "S" && matches!(at(end1), Some(' ' | '\u{a0}'));
            if !page_ref && accept_split(run1, number) {
                found = Some((run1, number, end2));
            }
        }
        // Contiguous: try every prefix length (`FO5` = `F`+`O5` or `FO`+`5`);
        // the listed words also apply to all leading letters (`CO2`, `TO5`).
        let letters = run1
            .find(|c: char| c.is_ascii_digit())
            .map_or(run1, |d| &run1[..d]);
        let listed = STOP_PREFIXES.contains(&letters)
            || TECH_PREFIXES.contains(&letters)
            || TOKEN_BLOCKLIST.contains(&run1);
        if found.is_none() {
            found = ERR_WORDS.iter().find_map(|w| {
                let number = run1.strip_prefix(w)?;
                valid_number(number).then(|| (&run1[..w.len()], number, end1))
            });
        }
        if found.is_none() && !listed {
            found = (1..=MAX_PREFIX.min(run1.len().saturating_sub(1)))
                .map(|k| (&run1[..k], &run1[k..]))
                .find(|(p, n)| accept_split(p, n))
                .map(|(p, n)| (p, n, end1));
        }
        let Some((prefix, number, end)) = found else {
            // `F5E1` in one run: only the two-part code (its parts alone
            // are not reported).
            if let Some(end2) = two_part_end(i, i) {
                push(&mut out, &text[byte(i)..byte(end2)]);
            }
            i = end1.max(i + 1);
            continue;
        };
        let (start_b, end_b) = (byte(i), byte(end));
        let (before, after) = (&text[..start_b], &text[end_b..]);
        if boundary_at(end)
            && !is_paper_size(prefix, number, before, after)
            && !is_tool_size(prefix, before, after)
        {
            // `F5 E1`: the two-part code first (a table row's code), then
            // its parts.
            if number.bytes().all(|b| b.is_ascii_digit())
                && let Some(end2) = two_part_end(i, end)
            {
                push(&mut out, &text[start_b..byte(end2)]);
            }
            push(&mut out, &text[start_b..end_b]);
        }
        i = end.max(i + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Vec<String> {
        extract_codes(text).into_iter().map(|c| c.raw).collect()
    }

    fn keys(text: &str) -> Vec<String> {
        extract_codes(text)
            .into_iter()
            .map(|c| c.normalized)
            .collect()
    }

    #[test]
    fn ocr_variants_share_one_key() {
        for v in [
            "F05", "F-05", "FOS", "FO5", "F0S", "f-o5", "F 05", "F:05", "F–05", "Fo5", "F5", "F005",
        ] {
            assert_eq!(normalize_code(v), "F5", "{v}");
        }
        assert_eq!(normalize_code("F-05"), normalize_code("FOS"));
        assert_eq!(normalize_code("FOS"), normalize_code("F05"));
        // I/l → 1, B → 8, Z → 2, S → 5.
        assert_eq!(normalize_code("HI"), "H1");
        assert_eq!(normalize_code("E1l"), "E11");
        assert_eq!(normalize_code("El5"), "E15");
        assert_eq!(normalize_code("EB"), "E8");
        assert_eq!(normalize_code("E2Z"), "E22");
        assert_eq!(normalize_code("ES"), "E5");
    }

    #[test]
    fn prefix_letters_are_not_folded() {
        // The first character always stays a letter, even a confusable one.
        assert_eq!(normalize_code("S05"), "S5");
        assert_eq!(normalize_code("B12"), "B12");
        assert_eq!(normalize_code("OE5"), "OE5");
        // Non-confusable letters extend the prefix; an uppercase L is a letter.
        assert_eq!(normalize_code("UE1"), "UE1");
        assert_eq!(normalize_code("FL5"), "FL5");
        // Digits never become letters.
        assert_eq!(normalize_code("E05"), "E5");
        assert_eq!(normalize_code("e24"), "E24");
    }

    #[test]
    fn err_prefix() {
        for v in [
            "Err 5", "ERR5", "err-5", "ERROR 5", "Error5", "ERR:5", "ErrO5", "ERR05", "Fehler 5",
            "FEHLER05",
        ] {
            assert_eq!(normalize_code(v), "ERR5", "{v}");
        }
    }

    #[test]
    fn non_codes_are_only_uppercased() {
        assert_eq!(normalize_code(""), "");
        assert_eq!(normalize_code("--"), "");
        assert_eq!(normalize_code("230V"), "230V");
        assert_eq!(normalize_code("descale"), "DESCALE");
        assert_eq!(normalize_code("WM-10000"), "WM10000");
        assert_eq!(normalize_code("ABCD1"), "ABCD1");
        assert_eq!(normalize_code("E"), "E");
        assert_eq!(normalize_code("ERROR"), "ERROR");
        assert_eq!(normalize_code("E2X"), "E2X");
    }

    #[test]
    fn extracts_the_usual_code_shapes() {
        let text = "Display shows E2 or E24. Err 5: pump. F-03 means door. H1, then U4!";
        assert_eq!(codes(text), ["E2", "E24", "Err 5", "F-03", "H1", "U4"]);
        assert_eq!(keys(text), ["E2", "E24", "ERR5", "F3", "H1", "U4"]);
        assert_eq!(codes("Code E:15 (ERR-05)"), ["E:15", "ERR-05"]);
        assert_eq!(codes("Fehler F 11 – Abfluss"), ["F 11"]);
        assert_eq!(codes("E1/E2"), ["E1", "E2"]);
        // OCR'd codes with a confusable keep at least one digit.
        assert_eq!(keys("Error FO5 drain blocked"), ["F5"]);
        assert_eq!(keys("Error F0S drain blocked"), ["F5"]);
    }

    #[test]
    fn duplicates_are_reported_once() {
        assert_eq!(codes("F05 ... F-05 ... FO5 ... E24"), ["F05", "E24"]);
        // Zero padding does not make a different code.
        assert_eq!(codes("E05 ... E5 ... ERR05 ... Err 5"), ["E05", "ERR05"]);
    }

    #[test]
    fn ordinary_words_are_not_codes() {
        for t in [
            "ON",
            "TO",
            "SOS",
            "IS",
            "Turn ON the appliance",
            "GO TO 5 STEPS",
            "ON 2 SIDES",
            "AND 3",
            "Nr 5",
            "No. 5",
            "p 12",
            "see p. 12",
            "S. 12",
            "Seite 3",
            "page 7",
            "ZOO",
            "BOSS",
            "OK",
        ] {
            assert!(codes(t).is_empty(), "{t}: {:?}", codes(t));
        }
    }

    #[test]
    fn units_values_and_designations_are_not_codes() {
        for t in [
            "230V 50Hz",
            "230 V ~ 50 Hz",
            "10A",
            "2 kg",
            "1200 rpm",
            "IP44",
            "IPX4",
            "DN 15",
            "PN 10",
            "LR6 batteries",
            "CR2",
            "MP3",
            "USB 3",
            "KW 12",
            "PM2.5",
            "V1.2",
            "WM-1000",
            "EN 60335",
            "ISO 9001",
            "D-80331 München",
            "CO2-neutral 3%",
            "E24a",
            "E24%",
            "E5°C",
            "E2,5 bar",
            "x1",
            "Ä5",
            "ÄE5",
            "CO2",
            "H2O",
            "O2",
            "TO5",
        ] {
            assert!(codes(t).is_empty(), "{t}: {:?}", codes(t));
        }
    }

    #[test]
    fn paper_sizes_are_not_codes() {
        for t in [
            "Load A4 paper",
            "A4",
            "A3, A4 and A5",
            "DIN A4",
            "Format: A6",
            "Papierformat A5",
            "B5 paper",
            "C6 envelope",
            "A2 sheets",
            "size A0",
        ] {
            assert!(codes(t).is_empty(), "{t}: {:?}", codes(t));
        }
        // A code keyword before it makes it a code; other A codes are codes.
        assert_eq!(codes("Error A4: filter"), ["A4"]);
        assert_eq!(codes("Fehler: A3"), ["A3"]);
        assert_eq!(
            codes("A1 Indoor PCB fault, C4 sensor, A9 valve"),
            ["A1", "C4", "A9"]
        );
    }

    #[test]
    fn leading_zeros_are_dropped() {
        assert_eq!(normalize_code("E05"), normalize_code("E5"));
        assert_eq!(normalize_code("ERR05"), normalize_code("ERR5"));
        assert_eq!(normalize_code("E0"), "E0");
        assert_eq!(normalize_code("E00"), "E0");
        assert_eq!(normalize_code("EOO"), "E0");
        assert_eq!(normalize_code("E010"), "E10");
        assert_eq!(normalize_code("E100"), "E100");
    }

    #[test]
    fn error_words_with_a_number_are_codes() {
        for (t, raw) in [
            ("Error 5: pump", "Error 5"),
            ("ERROR 5 pump", "ERROR 5"),
            ("Error5 pump", "Error5"),
            ("error-5", "error-5"),
            ("Fehler 3 – Pumpe", "Fehler 3"),
            ("FEHLER:03", "FEHLER:03"),
            ("Err 5", "Err 5"),
        ] {
            let found = extract_codes(t);
            assert_eq!(found.len(), 1, "{t}: {found:?}");
            assert_eq!(found[0].raw, raw, "{t}");
        }
        assert_eq!(keys("Error 5 pump"), ["ERR5"]);
        assert_eq!(keys("Error5"), ["ERR5"]);
        assert_eq!(keys("Fehler 03"), ["ERR3"]);
        // An error word followed by a code is not itself a code.
        assert_eq!(codes("Error F05 drain"), ["F05"]);
        assert_eq!(codes("Fehler E24"), ["E24"]);
        for t in ["Errors 5", "Errorcode", "Error", "Error 2019", "error s"] {
            assert!(codes(t).is_empty(), "{t}: {:?}", codes(t));
        }
    }

    #[test]
    fn screw_torx_and_tech_designations_are_not_codes() {
        for t in [
            "M6 x 20",
            "M6x20",
            "M8 Schraube",
            "M4-Schrauben",
            "Schraube M8 lösen",
            "screw M4",
            "M5 mm",
            "M6×20",
            "Torx T20",
            "Torx-T20",
            "T20 Torx",
            "LED 3",
            "LED3",
            "CH 1",
            "PC 2",
            "S 12",
            "siehe S 12",
        ] {
            assert!(codes(t).is_empty(), "{t}: {:?}", codes(t));
        }
        // Without the context they are codes.
        assert_eq!(codes("M6 blinkt"), ["M6"]);
        assert_eq!(codes("T20 erscheint"), ["T20"]);
        assert_eq!(codes("M6 xenon"), ["M6"]);
        assert_eq!(codes("S12, S-13"), ["S12", "S-13"]);
    }

    #[test]
    fn query_tokens_become_code_keys_only_when_code_shaped() {
        for (q, key) in [
            ("E24", "E24"),
            ("e24", "E24"),
            ("E05", "E5"),
            ("F-05", "F5"),
            ("f05", "F5"),
            ("FOS", "F5"),
            ("FO5", "F5"),
            ("F0S", "F5"),
            ("Err 5", "ERR5"),
            ("err5", "ERR5"),
            ("Error 5", "ERR5"),
            ("error5", "ERR5"),
            ("Fehler 5", "ERR5"),
            ("H1", "H1"),
            ("EO", "E0"),
            ("ECO 2", "EC2"),
        ] {
            assert_eq!(query_code_key(q).as_deref(), Some(key), "{q}");
        }
        for q in [
            "es", "to", "so", "no", "is", "on", "errors", "SOS", "ES", "TO", "ON", "IS", "HI",
            "CO", "Fos", "fos", "ERRORS", "err", "error", "descale", "230V", "50hz", "IP44",
            "ipx4", "co2", "CO2", "to5", "TO5", "usb3", "", "-", "E1234", "Ä5", "E5°", "piept",
            "LED3", "B12x",
        ] {
            assert_eq!(query_code_key(q), None, "{q}");
        }
    }

    #[test]
    fn query_tokens_ignore_surrounding_punctuation() {
        for q in [
            "E24.",
            "E24,",
            "E24;",
            "E24:",
            "E24?",
            "E24!",
            "(E24)",
            "[E24]",
            "\"E24\"",
            "'E24'",
            "E24).",
            "(E24?)",
            "\u{201c}E24\u{201d}",
            "\u{ab}E24\u{bb}",
            " E24 ",
            ":E24",
            "(e-24),",
        ] {
            assert_eq!(query_code_key(q).as_deref(), Some("E24"), "{q:?}");
        }
        assert_eq!(query_code_key("F05,").as_deref(), Some("F5"));
        assert_eq!(query_code_key("(FOS)").as_deref(), Some("F5"));
        assert_eq!(query_code_key("\"Err 5\".").as_deref(), Some("ERR5"));
        assert_eq!(query_code_key("E:15.").as_deref(), Some("E15"));
        // Stripping never turns a word or a technical designation into a code.
        for q in [
            "(es)", "to.", "\"so\"", "(IP44)", "co2.", "230V,", "(Fos)", "...", "()", "E2.4",
            "E24/", "#E24", "E24%",
        ] {
            assert_eq!(query_code_key(q), None, "{q:?}");
        }
    }

    #[test]
    fn extracted_codes_round_trip_through_the_query_key() {
        let text = "E2 E24 Err 5 F-03 H1 U4 FO5 F0S E:15 ERR-05 F 11 Error 7 Fehler 8 ECO 2 \
            SB 12 A1 C4 A9 M6 T20 E05 Error A4 dE5 UE1 FL5";
        let found = extract_codes(text);
        assert!(found.len() > 20, "{found:?}");
        for f in found {
            assert_eq!(query_code_key(&f.raw), Some(f.normalized.clone()), "{f:?}");
        }
    }

    #[test]
    fn dotted_codes() {
        // A dot between the capitals and the number, as on boiler displays.
        assert_eq!(
            codes("F.28 No ignition. S.42 flap closed."),
            ["F.28", "S.42"]
        );
        assert_eq!(keys("F.28 No ignition. S.42 flap closed."), ["F28", "S42"]);
        // Typed with or without the dot, the key is the same.
        for q in ["F.28", "F28", "f.28", "F 28", "F-28", "(F.28)"] {
            assert_eq!(query_code_key(q).as_deref(), Some("F28"), "{q:?}");
        }
        // Not codes: abbreviations, page references with a space, decimals,
        // versions, lowercase, and a dot anywhere but after the letters.
        for t in [
            "Abb.3", "ABB.3", "TAB.2", "Fig.3", "FIG.3", "No.5", "NO.5", "Nr.5", "S. 12", "PM2.5",
            "V1.2", "F.2.1", "f.28",
        ] {
            assert!(codes(t).is_empty(), "{t:?}: {:?}", codes(t));
        }
        for q in ["V1.2", "PM2.5", "E2.4", "F.", ".28"] {
            assert_eq!(query_code_key(q), None, "{q:?}");
        }
    }

    #[test]
    fn two_part_codes() {
        // Printed with a space: the two-part code (first, so a table row
        // takes it whole) and its parts.
        assert_eq!(keys("F5 E1 The door is not locked."), ["F5E1", "F5", "E1"]);
        assert_eq!(codes("F5 E1 The door")[0], "F5 E1");
        // Printed in one run: only the two-part code.
        assert_eq!(keys("Display shows F5E1."), ["F5E1"]);
        assert_eq!(keys("F05-E01"), ["F5E1", "F5", "E1"]);
        // Typed either way, with or without zeros: one key.
        for q in [
            "F5 E1", "F5E1", "f5e1", "F5-E1", "F05 E01", "F05E01", "(F5 E1)",
        ] {
            assert_eq!(query_code_key(q).as_deref(), Some("F5E1"), "{q:?}");
            assert_eq!(normalize_code(q), "F5E1", "{q:?}");
        }
        // Not two-part codes: the same prefix twice (a list), two
        // separators, long parts (model numbers), listed prefixes,
        // chemistry, lowercase in the text.
        assert_eq!(keys("E1 E2 E3"), ["E1", "E2", "E3"]);
        for t in ["WM14T391", "SMV4HCX48E", "H2O2", "IP44 F2", "f5e1", "F5 e1"] {
            assert!(
                !keys(t).iter().any(|k| two_part(k).is_some()),
                "{t:?}: {:?}",
                keys(t)
            );
        }
        assert!(codes("WM14T391").is_empty());
        assert!(codes("H2O2").is_empty());
        for q in [
            "F5  E1", "F-5 E-1", "E1E2", "WM14T391", "H2O2", "IP44F2", "F123E1",
        ] {
            assert_eq!(query_code_key(q), None, "{q:?}");
        }
    }

    #[test]
    fn display_codes() {
        for (t, k) in [
            ("dE", "DE"),
            ("de", "DE"),
            ("UE", "UE"),
            ("OE", "OE"),
            ("4C", "4C"),
            ("5E", "5E"),
            ("L", "L"),
            ("Sd", "SD"),
            ("tE.", "TE"),
            ("1C", "1C"),
        ] {
            assert_eq!(display_code_key(t).as_deref(), Some(k), "{t:?}");
        }
        for t in ["", "1", "12", "ABC", "WMA", "E5", "d-E", "dé"] {
            assert_eq!(display_code_key(t), None, "{t:?}");
        }
        // As a search word only when written like a code.
        for (t, k) in [
            ("dE", "DE"),
            ("LE", "LE"),
            ("L", "L"),
            ("4C", "4C"),
            ("UE", "UE"),
        ] {
            assert_eq!(query_display_code_key(t).as_deref(), Some(k), "{t:?}");
        }
        for t in [
            "de", "le", "Le", "De", "An", "Sd", "u", "A", "I", "the", "USB", "E24", "4c",
        ] {
            assert_eq!(query_display_code_key(t), None, "{t:?}");
        }
        // An explicit lookup takes any case, and still every code key.
        assert_eq!(lookup_code_key("de").as_deref(), Some("DE"));
        assert_eq!(lookup_code_key("E:15").as_deref(), Some("E15"));
        assert_eq!(lookup_code_key("F5E1").as_deref(), Some("F5E1"));
        assert_eq!(lookup_code_key("washer"), None);
    }

    #[test]
    fn display_codes_are_not_folded() {
        // `dB`, `GB`, `CO` must not become the ordinary codes `D8`, `G8`, `C0`.
        for (t, k) in [
            ("dB", "DB"),
            ("GB", "GB"),
            ("CO", "CO"),
            ("OE", "OE"),
            ("bS", "BS"),
        ] {
            assert_eq!(display_code_key(t).as_deref(), Some(k), "{t:?}");
            assert_eq!(card_code_key(t), k, "{t:?}");
        }
        // Unit symbols are not searched or read as display codes.
        for t in ["dB", "GB", "kW", "MB", "Hz"] {
            assert_eq!(query_display_code_key(t), None, "{t:?}");
        }
        // Ordinary codes keep their key, look-alikes included.
        for (t, k) in [
            ("EO", "E0"),
            ("F05-E01", "F5E1"),
            ("E 05", "E5"),
            ("dE", "DE"),
        ] {
            assert_eq!(card_code_key(t), k, "{t:?}");
        }
        assert_eq!(lookup_code_key("dB").as_deref(), Some("DB"));
        assert_eq!(lookup_code_key("D8").as_deref(), Some("D8"));
    }

    #[test]
    fn dotted_designations_are_not_codes() {
        for t in [
            "H.264 video",
            "H.265",
            "an M.2 slot",
            "see A.1",
            "Appendix A.12",
        ] {
            assert!(codes(t).is_empty(), "{t:?}: {:?}", codes(t));
        }
        for q in ["H.264", "h.265", "M.2", "A.1"] {
            assert_eq!(query_code_key(q), None, "{q:?}");
        }
        // Boiler codes with a dot stay codes; the undotted forms are codes.
        assert_eq!(keys("F.28 S.42 H.20 M.20"), ["F28", "S42", "H20", "M20"]);
        assert_eq!(query_code_key("H264").as_deref(), Some("H264"));
    }

    #[test]
    fn code_lists_are_not_two_part_codes() {
        assert_eq!(keys("E1 F2 E3"), ["E1", "F2", "E3"]);
        assert_eq!(keys("Codes E1 F2 E3 F4."), ["E1", "F2", "E3", "F4"]);
        assert_eq!(keys("E1 F2E3"), ["E1"]);
        // Alone, a pair still is one.
        assert_eq!(
            keys("F5 E1 door open, E3 later"),
            ["F5E1", "F5", "E1", "E3"]
        );
        assert_eq!(keys("The F5 E1 code"), ["F5E1", "F5", "E1"]);
        assert_eq!(
            two_part_code_parts("F05 E01"),
            Some(["F5".to_owned(), "E1".to_owned()])
        );
        assert_eq!(two_part_code_parts("E05"), None);
    }

    #[test]
    fn hostile_input_is_bounded() {
        let text = (0..5000)
            .map(|i| format!("E{} ", i % 1000))
            .collect::<String>();
        assert_eq!(extract_codes(&text).len(), MAX_CODES_PER_TEXT);
        assert!(extract_codes(&"Ö".repeat(10_000)).is_empty());
    }
}
