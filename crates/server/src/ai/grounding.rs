//! The grounding check of AI text (AI rule 5): every code, number and part
//! number in AI-written text must appear on the page it describes (its
//! text or OCR), otherwise the item is dropped and counted. Web addresses
//! are held to the same rule: a model must never introduce one.
//!
//! Both texts are NFKC-normalised first, so full-width and other
//! compatibility forms compare as their plain form (`Ｅ９９` is `E99`).
//! Any numeric character ([`char::is_numeric`]) is a digit: `E٩٩` is a
//! claim too (it grounds only on a page that writes it the same way).
//!
//! A *claim* is a word with a digit in it (`E24`, `3`, `1,5`, `230V`,
//! `WM14T409`), or a code prefix directly followed by a number word: that
//! pair is one claim, so `F 24` is not grounded by a `24` elsewhere on the
//! page. A prefix is
//! * a word of one to four letters, in any case, that is not a stop word
//!   (`F 24`, `e 24`, `Err 5`; [`manualhive_core::STOP_PREFIXES`] and
//!   [`STOP_WORDS`] list the words that never are: `at 5`, `in 2`,
//!   `um 5`, `à 5`, `per 3`, `step 3`), followed by the number after plain
//!   whitespace only (`F, 24` is two claims), and not itself right after a
//!   number (`230 V 50 Hz`: `V` is a unit, not a prefix); or
//! * an error or warning word of any length and in any language of the
//!   household ([`ERROR_WORDS`]: `Error 24`, `Fehler 24`, `Störung 24`,
//!   `Code 24`, `Warning 24`), also as a compound or a hyphenated part
//!   (`Fehlermeldung 24`, `Störcode 24`, `Error-Code 24`, `Foutcode 24`),
//!   followed by the number after whitespace, optionally behind `#`, an
//!   opening bracket or quote (`Code #24`, `error (24)`, `Error [24]`,
//!   `Error "24"`), or a `.` after an abbreviation (`Err. 5`,
//!   `Fehler-Nr. 5`). Error words that are not warning words also take a
//!   `:` or a dash first (`Error: 24`, `Error: #24`, `Error – 24`;
//!   `Warning: 230 V` is no pair). A word for "number" may stand in
//!   between (`Fehler Nr. 24`, `Error no. 24`, `error number 24`,
//!   `Erreur n° 24`, `Errore n. 24`). Cyrillic and other scripts are out of
//!   scope. A lower-case `e` before a quantity is the Italian "and"
//!   (`acqua e 1 bustina`), not a prefix.
//!
//! The page's own pairs are built by the same rule, so a pair grounds the
//! same pair on the page, spaced or not (`E 24` = `E24` = `E-24`). An
//! error-word claim is also grounded by the same number behind another
//! error word (`Error 24` by `Fehler 24` or `Err. 024`: the model writes
//! in the household languages), but never by a letter code with that
//! number (`Error 24` is dropped on a page that only has `E24`): the
//! display shows `E24`, and the text must say so.
//!
//! A hyphen (`-`, `‐`, `‑`) between two letters or digits joins them. The
//! other dashes join less (`220–240` = `220-240`, but `E24—drain`,
//! `F05–motor` and the range `E10–E24` are separate words), except that
//! every dash joins a code prefix to its number: one to four capitals or
//! one or two letters that are not a stop word (`F—24`, `AB–24`, `f—24`
//! are `F24`, `AB24`, `F24`; prose such as `Wait—24 hours` or `Max—9 kg`
//! does not join; see [`dash_joins`]). Such a prefix also pairs with its
//! number across a spaced dash (`F – 24`, `UL — 5`), and one or two
//! capitals join their number across `⸺ ~ _ · :` (`F:24`). Error words
//! pair across dashes and arrows too (`Error→24`, `Err.—24`, `Alarm—24`).
//! At the start of a word, right before a digit, a dash
//! other than the em dash is a sign and part of the number: `-5 °C` (or
//! `−5 °C`, `–5 °C`) is not grounded by `5 °C`, nor `5 °C` by `-5 °C`.
//!
//! Claims compare by their *key*: letters upper-cased, digits as written,
//! every other separator dropped, except that
//! * a `.` or `,` between two digits is kept, as `.`: decimal commas and
//!   points are the same (`1,5` = `1.5`), but a number never loses its
//!   separator (`1,5` ≠ `15`, `2.30` ≠ `230`). There is one exception:
//!   a number in groups of exactly three digits after a first group of one
//!   to three (`1.400`, `1,400`, `10.000`, and `1 400` with a space, thin
//!   space or no-break space) also matches its digits ungrouped (`1400`),
//!   both ways round, so `1.400 U/min` is grounded by `1400 rpm`;
//!   `1,5` ≠ `15` and `2.30` ≠ `230` still hold;
//! * any other separator between two digits becomes `-` (`10-20`, `2/3`
//!   are `10-20` and `2-3`, never `1020` or `23`).
//!
//! So `E-24`, `e24` and `E 24` on the page ground `E24`. Codes (words with
//! letters and no decimal separator) are also compared by their code key
//! (`E02` grounds `E2`, see [`manualhive_core::query_code_key`]). A number
//! also grounds when it is a number part of a word on the page (`E24` on
//! the page grounds `24`, `230V` grounds `230`), and the page's own pairs
//! (`F 24`, `230 V`) ground their joined form.

use std::collections::HashSet;

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use manualhive_core::{STOP_PREFIXES, query_code_key};

/// What a page offers to ground claims in.
#[derive(Debug, Clone, Default)]
pub struct Grounder {
    keys: HashSet<String>,
    lower: String,
    /// The text as [`fold`]ed words, with a space at both ends.
    folded: String,
    /// The [`Clauses`] of each line and sentence of the text.
    segments: Vec<Clauses>,
}

/// `text` as lower-case words without accents, joined by single spaces
/// (for "is this label on the page": `Küche` matches `KUCHE` and
/// `küche,`).
pub fn fold(text: &str) -> String {
    let lower = DecomposingNormalizerBorrowed::new_nfkd()
        .normalize(text)
        .to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut gap = false;
    for c in lower.chars() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// `text` in Unicode normalisation form NFKC.
fn nfkc(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfkc()
        .normalize(text)
        .into_owned()
}

/// One list per language; see [`STOP_WORDS`].
const STOP_ENGLISH: &[&str] = &[
    "a", "add", "ago", "also", "am", "are", "bake", "be", "been", "boil", "cook", "heat", "lay",
    "pour", "both", "but", "can", "cut", "dial", "did", "does", "done", "down", "dry", "each",
    "even", "ever", "every", "few", "fill", "fit", "from", "get", "gets", "give", "got", "had",
    "has", "have", "here", "hold", "how", "i", "into", "item", "its", "just", "keep", "last",
    "less", "let", "like", "line", "long", "low", "made", "make", "many", "may", "mid", "mix",
    "more", "most", "much", "must", "need", "new", "next", "nor", "now", "off", "old", "once",
    "only", "open", "our", "out", "over", "own", "page", "past", "plus", "push", "put", "rate",
    "read", "rest", "row", "rows", "run", "runs", "same", "say", "says", "see", "sets", "show",
    "side", "size", "some", "step", "such", "take", "than", "that", "them", "then", "they", "this",
    "time", "too", "top", "try", "turn", "upto", "use", "uses", "very", "wait", "want", "was",
    "way", "were", "what", "when", "who", "why", "with", "yet", "you",
    "your", // Steps, sections and figures.
    "chapter", "figure", "mode", "part", "section", // Months.
    "jan", "feb", "mar", "apr", "jun", "june", "jul", "july", "aug", "sep", "sept", "oct", "nov",
    "dec",
];

const STOP_GERMAN: &[&str] = &[
    "alle",
    "als",
    "bin",
    "dreh",
    "drück",
    "füll",
    "gib",
    "gieß",
    "koch",
    "lass",
    "nimm",
    "also",
    "auch",
    "beim",
    "bzw",
    "dann",
    "doch",
    "eine",
    "etwa",
    "fast",
    "für",
    "gut",
    "hat",
    "ihr",
    "ins",
    "ist",
    "ja",
    "je",
    "jede",
    "kann",
    "kein",
    "mal",
    "man",
    "mehr",
    "muss",
    "nach",
    "noch",
    "nur",
    "ob",
    "oder",
    "ohne",
    "pro",
    "rund",
    "sein",
    "seite",
    "sind",
    "std",
    "um",
    "usw",
    "vor",
    "wann",
    "was",
    "weil",
    "wenn",
    "wie",
    "wird",
    "über",
    // Steps, sections and figures.
    "abb",
    "abschnitt",
    "bild",
    "kapitel",
    "modus",
    "schritt",
    "teil",
    // Months.
    "mär",
    "mai",
    "juni",
    "juli",
    "okt",
    "dez",
];

const STOP_FRENCH: &[&str] = &[
    "aux", "avec", "avez", "doit", "eau", "été", "fait", "faut", "font", "met", "mets", "mis",
    "peut", "ce", "ces", "chez", "dans", "donc", "env", "est", "ils", "leur", "mais", "ni", "nos",
    "ou", "où", "par", "pas", "peu", "plus", "pour", "puis", "que", "qui", "sa", "se", "ses", "si",
    "soit", "son", "sont", "sous", "sur", "ta", "te", "tous", "tout", "très", "une", "vers",
    "à", // Steps, sections and figures.
    "étape", "chapitre", "partie", // Months.
    "janv", "févr", "fevr", "mars", "avr", "mai", "juin", "juil", "août", "aout", "déc",
];

const STOP_ITALIAN: &[&str] = &[
    "ad", "ai", "al", "fa", "fai", "usa", "va", "cca", "che", "chi", "come", "con", "cui", "dai",
    "dal", "dei", "di", "dopo", "fino", "fra", "già", "gli", "ha", "ho", "lo", "ma", "nel", "non",
    "ogni", "più", "poi", "se", "si", "sono", "su", "sul", "tra", "una", "uno", "è",
    // Steps, sections and figures.
    "fase", "modo", "passo", "capitolo", "parte", // Months.
    "gen", "mag", "giu", "lug", "ago", "set", "ott", "dic",
];

const STOP_DUTCH: &[&str] = &[
    "aan",
    "al",
    "doe",
    "druk",
    "duw",
    "geef",
    "giet",
    "haal",
    "houd",
    "kies",
    "knop",
    "kook",
    "laad",
    "laat",
    "meng",
    "neem",
    "spoel",
    "vul",
    "zet",
    "bij",
    "dan",
    "dat",
    "dit",
    "door",
    "een",
    "elk",
    "elke",
    "er",
    "het",
    "hij",
    "je",
    "kan",
    "maar",
    "met",
    "moet",
    "na",
    "naar",
    "niet",
    "nog",
    "om",
    "ong",
    "ook",
    "op",
    "over",
    "te",
    "tot",
    "uit",
    "van",
    "voor",
    "wat",
    "wel",
    "wie",
    "ze",
    "zijn",
    "zo",
    // Steps, sections and figures.
    "stap",
    "fase",
    "deel",
    "hoofdstuk",
    // Months.
    "mrt",
    "mei",
    "juni",
    "juli",
];

/// Lower-case words that never start a pair, on top of
/// [`manualhive_core::STOP_PREFIXES`]: function words, short verbs and
/// nouns that stand before a number in running text, step, section and
/// figure words (`Stap 3`, `Bild 7`, `Teil 3`) and month names, full and
/// short (`Mai 2023`), in EN, DE, FR, IT and NL. Only words of one to four
/// letters can start a pair at all; the longer ones are listed for the
/// reader. Single letters stay out (`F 24`, `E 24`, `P 2024` are codes),
/// and so does `e` (Italian "and"): `e 24` is a code.
pub const STOP_WORDS: &[&[&str]] = &[
    STOP_ENGLISH,
    STOP_GERMAN,
    STOP_FRENCH,
    STOP_ITALIAN,
    STOP_DUTCH,
];

/// Error and warning words (lower-case) that start a pair at any length:
/// `Error 24`, `Fehler 24`, `Code 24`, `Warning 24`. Compounds and
/// hyphenated words match too, see [`error_word`]. Cyrillic and other
/// scripts are out of scope: the household languages are EN, DE, FR, IT
/// and NL.
pub const ERROR_WORDS: &[&str] = &[
    // English
    "error",
    "err",
    "fault",
    "malfunction",
    "code",
    "alarm",
    "alert",
    "warning",
    // German
    "fehler",
    "störung",
    "stoerung",
    "storung",
    "fehlfunktion",
    "meldung",
    "warnung",
    // French
    "erreur",
    "défaut",
    "defaut",
    "défaillance",
    "defaillance",
    "anomalie",
    "panne",
    "alarme",
    "avertissement",
    // Italian
    "errore",
    "guasto",
    "avaria",
    "codice",
    "allarme",
    "anomalia",
    "avviso",
    // Dutch
    "storing",
    "fout",
    "waarschuwing",
];

/// Starts of compound error words: `Fehlermeldung`, `Störcode`,
/// `Stoermeldung`, `Foutcode`, `Erreurs`, `Storingscode`.
const ERROR_STEMS: &[&str] = &["fehler", "stör", "stoer", "storing", "fout", "erreur"];

/// Ends of compound error words: `Errorcode`, `Fehlercode`,
/// `Störmeldung`.
const ERROR_ENDS: &[&str] = &["code", "meldung"];

/// Words for "number" that may stand between an error word and its number
/// (`Fehler Nr. 24`, `Error no. 24`, `Erreur n° 24`; `nº` is `no` after
/// NFKC). `n` counts only with `°`.
const NUMBER_WORDS: &[&str] = &["no", "nr", "n", "number", "nummer", "numéro", "numero"];

/// A word of `text` and what stands between it and the previous word.
#[derive(Debug, Clone)]
struct Word {
    text: String,
    gap: String,
    /// For the last word: what stands after it (`50 %`).
    tail: String,
}

/// A hyphen, dash or minus: `-`, `‐ ‑ ‒ – — ―` (U+2010–U+2015) or `−`
/// (U+2212). How each joins two words is [`dash_joins`]; all but the em
/// dash and the horizontal bar are a sign at the start of a number (`–5`
/// is `-5`).
pub(crate) fn is_minus(c: char) -> bool {
    matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}')
}

/// An em dash or horizontal bar (`—`, `―`): prose punctuation.
fn is_long_dash(c: char) -> bool {
    matches!(c, '\u{2014}' | '\u{2015}')
}

/// A run of letters that is a code prefix before a number written with a
/// dash (`F—24`, `UL – 5`): one to four letters, all in capitals (`F`,
/// `AB`, `UL`, `FE`; stop words too: `AB` is German "from" but also a code
/// prefix), or one or two letters that are not a lower-case stop word
/// (`f—24`, `Wi—24`, `Er—24`, `Ab—24`). A longer word in lower or mixed
/// case is prose before a number (`Wait—24 hours`, `Max—9 kg`,
/// `Spin—1400 rpm`, `Use—5 tablets`), and so is a short lower-case stop
/// word (`Up to—1400 rpm`).
fn code_run(run: &str) -> bool {
    let n = run.chars().count();
    let capital = run.chars().next().is_some_and(char::is_uppercase);
    (1..=4).contains(&n)
        && run.chars().all(char::is_alphabetic)
        && (run.chars().all(char::is_uppercase) || (n <= 2 && (capital || !stop_word(run))))
}

/// Whether the dash `c` between `cur` (the word so far) and `next` joins
/// them into one word:
/// * hyphens (`-`, `‐`, `‑`) join any two letters or digits (`E-24`,
///   `WM14-AB`, `Error-Code`);
/// * every dash joins a code prefix ([`code_run`]) to the digit after it:
///   `E–24`, `F—24`, `AB–24`, `UL—5`, `f—24` are one code each, so an
///   invented code is never grounded by its bare number. An error word
///   such as `Err` or `Code` pairs with the number instead (see
///   [`pair_at`]). Prose (`Wait—24 hours`, `Max—9 kg`) does not join;
///   the cost: an invented code in lower or mixed case of three or four
///   letters (`Abc—24`) is grounded by its bare number;
/// * an em dash or horizontal bar otherwise joins two digits only
///   (`220—240`), so `E24—drain fault` is `E24` and `drain`;
/// * the other dashes (`‒ – −`) otherwise join two digits or two letters,
///   but never a digit to a letter (`F05–motor`, the code range
///   `E10–E24`) or a longer word to a digit (`Synthetics–30`).
fn dash_joins(c: char, cur: &str, next: char) -> bool {
    let Some(prev) = cur.chars().next_back() else {
        return false;
    };
    if is_hyphen(c) {
        return next.is_alphanumeric();
    }
    if prev.is_alphabetic() && next.is_numeric() {
        // A letter before a digit: a code prefix (`E–24`, `AB—24`).
        let run = letter_run(cur);
        // An error word pairs with its number across the dash instead
        // (`Err–24` is `Err 24`).
        return code_run(&run) && !error_word(&run);
    }
    if is_long_dash(c) {
        return prev.is_numeric() && next.is_numeric();
    }
    if prev.is_numeric() {
        return next.is_numeric();
    }
    next.is_alphabetic() && prev.is_alphabetic()
}

/// A hyphen (`-`, `‐`, `‑`), which joins any two letters or digits.
fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '\u{2011}')
}

/// The letters at the end of `cur` (`WM14AB` → `AB`).
fn letter_run(cur: &str) -> String {
    let mut r: Vec<char> = cur
        .chars()
        .rev()
        .take_while(|c| c.is_alphabetic())
        .collect();
    r.reverse();
    r.into_iter().collect()
}

/// Other marks that join a code prefix of one or two capitals to its
/// number (`F⸺24`, `F~24`, `F_24`, `F·24`, `F:24`): the two- and
/// three-em dashes, `~`, `_`, `·` and `:`.
fn code_mark(c: char) -> bool {
    matches!(c, '\u{2E3A}' | '\u{2E3B}' | '~' | '_' | '·' | ':')
}

/// Marks between a code prefix of one or two capitals and its number,
/// with blanks around them allowed (`F#24`, `F=24`, `F (24)`, `F : 24`,
/// `F · 24`).
fn capital_gap(gap: &str) -> bool {
    let mut cs = gap.chars().filter(|c| !c.is_whitespace());
    cs.next()
        .is_some_and(|c| matches!(c, '#' | '=' | '(' | ':' | '·'))
        && cs.next().is_none()
}

/// Whether the letters at the end of `cur` are one or two (`A`, `In`,
/// `WM14At`): a short prefix that is prose, not a code, before a quantity
/// (see [`unit_follows`]).
fn short_run(cur: &str) -> bool {
    (1..=2).contains(&letter_run(cur).chars().count())
}

/// Whether `rest` starts with a number and a unit attached to it (`40 °C`,
/// `50 %`, `2 hours`, `5 parts`, `9kg`): a one- or two-letter word before
/// such a quantity is prose (`Programme A (40 °C)`, `In—2 hours`,
/// `At—40 °C`), not a code prefix, so the quantity is compared as it is.
fn unit_follows(rest: &[char]) -> bool {
    let mut i = 0;
    while i < rest.len()
        && (rest[i].is_numeric()
            || matches!(rest[i], '.' | ',')
                && rest.get(i + 1).is_some_and(|c| c.is_numeric())
                && i > 0)
    {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    let mut gap = String::new();
    while i < rest.len() && !rest[i].is_alphanumeric() {
        gap.push(rest[i]);
        i += 1;
    }
    if !attached(&gap) {
        return false;
    }
    if gap.chars().any(|c| matches!(c, '°' | '%' | '‰')) {
        return true;
    }
    let unit: String = rest[i..].iter().take_while(|c| c.is_alphabetic()).collect();
    !unit.is_empty() && unit_word(&unit)
}

/// Whether the number at `ws[j]` has a unit attached to it (`40 °C`,
/// `5 parts`; see [`unit_follows`]).
fn unit_after(ws: &[Word], j: usize) -> bool {
    let symbol = |gap: &str| {
        let mark: String = gap
            .chars()
            .take_while(|c| c.is_whitespace() || matches!(c, '°' | '%' | '‰'))
            .collect();
        mark.chars().any(|c| matches!(c, '°' | '%' | '‰'))
    };
    let Some(u) = ws.get(j + 1) else {
        return ws.get(j).is_some_and(|w| symbol(&w.tail));
    };
    symbol(&u.gap) || attached(&u.gap) && unit_word(&u.text)
}

/// Whether the short word `cur` (behind the word `prev` and the gap
/// `gap`) may be prose before a quantity (`Programme A (40 °C)`,
/// `In—2 hours`), so that the quantity is compared as it is: not after an
/// error word (`Code F—24 min`, `Fault F (24 min)` are codes), and one or
/// two capitals only after another word and a blank (`F (24 °C)`,
/// `AB—24 h` and `Mode: F (24 °C)` are codes; `Section A (5 parts)` is
/// not).
fn prose_prefix(cur: &str, prev: Option<&Word>, gap: &str) -> bool {
    let prev = prev.filter(|_| blank(gap));
    if prev.is_some_and(|p| error_word(&p.text)) {
        return false;
    }
    !capital_prefix(cur) || prev.is_some()
}

/// Whether `cur` is a code prefix of one or two capitals and nothing else
/// (`F`, `UL`).
fn capital_prefix(cur: &str) -> bool {
    (1..=2).contains(&cur.chars().count()) && cur.chars().all(char::is_uppercase)
}

/// The words of `text`: runs of letters and digits, keeping a dash (see
/// [`dash_joins`]), a [`code_mark`] after one or two capitals and before a
/// digit, `.`, `,` and `/` between two of them (`E-24`,
/// `220–240`, `1.5`, `2/3`) and a sign at the start of a number (`-5`,
/// `−5`).
fn words(text: &str) -> Vec<Word> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut gap = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1);
        // A one- or two-letter word before a quantity is prose, unless it
        // is a bare code (see [`prose_prefix`]).
        let prose = || prose_prefix(&cur, out.last(), &gap) && unit_follows(&chars[i + 1..]);
        let joins = if is_minus(c) {
            next.is_some_and(|&n| dash_joins(c, &cur, n))
                && (is_hyphen(c) || !(short_run(&cur) && prose()))
        } else if code_mark(c) {
            capital_prefix(&cur) && next.is_some_and(|n| n.is_numeric()) && !prose()
        } else {
            matches!(c, '.' | ',' | '/')
                && !cur.is_empty()
                && next.is_some_and(|n| n.is_alphanumeric())
        };
        let sign = is_minus(c)
            && !is_long_dash(c)
            && cur.is_empty()
            && next.is_some_and(|n| n.is_numeric());
        if c.is_alphanumeric() || joins || sign {
            cur.push(c);
        } else {
            if !cur.is_empty() {
                out.push(Word {
                    text: std::mem::take(&mut cur),
                    gap: std::mem::take(&mut gap),
                    tail: String::new(),
                });
            }
            gap.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(Word {
            text: cur,
            gap,
            tail: String::new(),
        });
    } else if let Some(last) = out.last_mut() {
        last.tail = gap;
    }
    out
}

fn has_digit(s: &str) -> bool {
    s.chars().any(char::is_numeric)
}

/// The comparison key of a word (see the module docs) and its number
/// parts (`E24-3` → `E24-3`, [`24`, `3`]; `1,5l` → `1.5L`, [`1.5`];
/// `-5` → `-5`, [`-5`]).
fn key_parts(word: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = word.chars().collect();
    let mut key = String::new();
    let mut numbers: Vec<String> = Vec::new();
    let mut number = String::new();
    // The previous kept character was a digit and a separator followed.
    let mut pending_sep: Option<char> = None;
    for (i, &c) in chars.iter().enumerate() {
        if c.is_numeric() {
            if let Some(sep) = pending_sep.take() {
                if matches!(sep, '.' | ',') {
                    key.push('.');
                    number.push('.');
                } else {
                    key.push('-');
                    numbers.push(std::mem::take(&mut number));
                }
            }
            key.push(c);
            number.push(c);
        } else if c.is_alphabetic() {
            pending_sep = None;
            if !number.is_empty() {
                numbers.push(std::mem::take(&mut number));
            }
            key.extend(c.to_uppercase());
        } else if i == 0
            && is_minus(c)
            && !is_long_dash(c)
            && chars.get(1).is_some_and(|n| n.is_numeric())
        {
            // A sign is part of the number.
            key.push('-');
            number.push('-');
        } else {
            // A separator: kept only between two digits.
            let after_digit = i > 0 && chars[i - 1].is_numeric();
            let before_digit = chars.get(i + 1).is_some_and(|n| n.is_numeric());
            if after_digit && before_digit {
                pending_sep = Some(c);
            } else if !number.is_empty() {
                numbers.push(std::mem::take(&mut number));
            }
        }
    }
    if !number.is_empty() {
        numbers.push(number);
    }
    (key, numbers)
}

fn key(word: &str) -> String {
    key_parts(word).0
}

/// The code key of a claim, for words with letters and without a decimal
/// separator (a plain number or `1.5` is never compared as a code).
fn code_key(word: &str, key: &str) -> Option<String> {
    if !key.chars().any(char::is_alphabetic) || key.contains('.') {
        return None;
    }
    query_code_key(word)
}

/// The key that an error-word claim (`Error 024`) shares with every other
/// error word and the same number: `err:24`.
fn err_key(number: &str) -> Option<String> {
    if number.is_empty() || !number.chars().all(char::is_numeric) {
        return None;
    }
    let trimmed = number.trim_start_matches('0');
    Some(format!(
        "err:{}",
        if trimmed.is_empty() { "0" } else { trimmed }
    ))
}

/// Words a legend meaning may add to the page's words (folded: lower-case,
/// no accents): articles, copulas, auxiliaries, a few prepositions and
/// "and" in EN/DE/FR/IT/NL. Everything else carries meaning and must be on
/// the page: negations and polarity words above all (`not`, `no`, `off`,
/// `on`, `open`, `low`, `more`, `only`, `nicht`, `kein`, `aus`, `ein`,
/// `auf`, `zu`, `an`, `pas`, `non`, `niet`, `geen`, `uit`, `aan`), and
/// words such as `mode`, `heat` or `dry`.
const LEGEND_FILLER: &[&str] = &[
    // English
    "a", "an", "the", "is", "are", "was", "were", "be", "been", "being", "am", "has", "have", "had",
    "will", "shall", "can", "may", "does", "do", "it", "of", "in", "at", "to", "for", "with", "by",
    "from", "and", // German
    "der", "die", "das", "den", "dem", "des", "eine", "einen", "einem", "einer", "eines", "ist",
    "sind", "war", "wird", "werden", "wurde", "hat", "haben", "kann", "es", "in", "im", "mit",
    "von", "vom", "bei", "beim", "fur", "zum", "zur", "und", // French
    "le", "la", "les", "l", "un", "une", "est", "sont", "etre", "ont", "sera", "de", "du", "d",
    "au", "aux", "dans", "pour", "avec", "par", "et", // Italian
    "il", "lo", "i", "gli", "uno", "una", "e", "sono", "ha", "hanno", "viene", "di", "da", "con",
    "per", "del", "della", "dello", "dei", "degli", "delle", "al", "alla", "nel", "nella",
    // Dutch
    "het", "een", "zijn", "wordt", "worden", "heeft", "hebben", "van", "met", "voor", "bij", "naar",
    "en",
];

/// Most words of a label that counts as printed on the page
/// ([`Grounder::prints_label`]): a label names a button or a marking, not
/// a sentence.
pub const MAX_PRINTED_LABEL_WORDS: usize = 6;

/// Negation words (folded), as a bit of their kind; 0 for other words.
/// Negations of one kind are the same for legend meanings: EN `not`,
/// `never` (`cannot` and `n't` are `not`, see [`legend_words`]); EN `no`;
/// DE `nicht`, `nie`, `niemals`; DE `kein…`; FR `ne` (`n'`), `pas`,
/// `jamais`; FR/IT `non`, IT `mai`; FR `aucun(e)`; IT `nessun(o/a)`; NL
/// `niet`, `nooit`; NL `geen`. `without`/`ohne`/`sans` are content words.
pub(crate) fn negation(w: &str) -> u16 {
    match w {
        "not" | "never" => 1,
        "no" => 1 << 1,
        "nicht" | "nie" | "niemals" => 1 << 2,
        "kein" | "keine" | "keinen" | "keinem" | "keiner" | "keines" => 1 << 3,
        "ne" | "n" | "pas" | "jamais" => 1 << 4,
        "non" | "mai" => 1 << 5,
        "aucun" | "aucune" => 1 << 6,
        "nessun" | "nessuno" | "nessuna" => 1 << 7,
        "niet" | "nooit" => 1 << 8,
        "geen" => 1 << 9,
        _ => 0,
    }
}

/// A word of a legend meaning that must be on the page: not empty, not a
/// number (numbers are claims, see [`Grounder::grounded`]), not a
/// [`LEGEND_FILLER`] word and not a [`negation`].
fn content_word(w: &str) -> bool {
    !w.is_empty() && !has_digit(w) && !LEGEND_FILLER.contains(&w) && negation(w) == 0
}

/// Folded words that start a new clause: "before", "after", "then", "but"
/// in EN/DE/FR/IT/NL (`avant de`, `prima di` by their first word).
const CLAUSE_WORDS: &[&str] = &[
    "before", "after", "then", "but", "bevor", "nachdem", "dann", "aber", "avant", "apres", "puis",
    "mais", "prima", "dopo", "poi", "ma", "voordat", "nadat", "daarna", "maar",
];

/// The clauses of `text`: cut at `, ; : . ! ? …` before a blank or the
/// end (so `1,5` and `e.g.` stay whole), at an em dash, and at any other
/// dash or minus with a blank on both sides (`Hot water inlet – cold water
/// outlet`, `Red light - fault`; `E-24` and `220–240` stay whole), and as
/// [`legend_words`], cut again before each of the [`CLAUSE_WORDS`].
pub(crate) fn clauses(text: &str) -> Vec<Vec<String>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, &(at, c)) in chars.iter().enumerate() {
        let next_alnum = chars.get(i + 1).is_some_and(|(_, n)| n.is_alphanumeric());
        let spaced = i > 0
            && chars[i - 1].1.is_whitespace()
            && chars.get(i + 1).is_none_or(|(_, n)| n.is_whitespace());
        let cut = matches!(c, '\u{2014}' | '\u{2015}')
            || is_minus(c) && spaced
            || matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | '\u{2026}') && !next_alnum;
        if cut {
            parts.push(&text[start..at]);
            start = at + c.len_utf8();
        }
    }
    parts.push(&text[start..]);
    let mut out = Vec::new();
    for part in parts {
        let mut clause: Vec<String> = Vec::new();
        for w in legend_words(part) {
            if CLAUSE_WORDS.contains(&w.as_str()) && !clause.is_empty() {
                out.push(std::mem::take(&mut clause));
            }
            clause.push(w);
        }
        if !clause.is_empty() {
            out.push(clause);
        }
    }
    out
}

/// The [`negation`] kinds that negate their whole clause: DE `nicht`,
/// `nie`, `niemals` and NL `niet`, `nooit`. Their place follows the verb
/// (`Öffnen Sie die Tür nicht während des Programms`, `Open de deur niet`,
/// `Tür nicht öffnen`), so every content word of their clause is negated.
const CLAUSE_NEGATIONS: u16 = 1 << 2 | 1 << 8;

/// How a negation heads a word directly (see [`Clauses::anchor`]).
const BEFORE: u8 = 1;
const ANYWHERE: u8 = 2;

/// A text cut into [`clauses`], with what each word negates.
///
/// A negation heads the next content word in its clause: in `Do not open
/// the door` it is `open` that is negated, not `door`. A negation of the
/// kind that already heads the word before it adds nothing (`ne … pas`,
/// `non … mai`). A negation with no content word after it in its clause
/// heads the last content word before it (`Do not open … never`), or,
/// with none, the first content word of every later clause (`Do not, under
/// any circumstances, open the door`). A DE/NL negation of
/// [`CLAUSE_NEGATIONS`] negates every content word of its clause as well
/// (`Öffnen Sie die Tür nicht während des Programms`: `offnen`, `tur` and
/// `wahrend` are negated).
#[derive(Debug, Clone, Default)]
struct Clauses {
    words: Vec<String>,
    /// The word range of each clause.
    ranges: Vec<std::ops::Range<usize>>,
    /// The [`negation`] kind of each word.
    neg: Vec<u16>,
    /// The negation kinds heading each word (0: not negated).
    head: Vec<u16>,
    /// The word a negation heads directly: [`BEFORE`] when the negation
    /// stands before it (`not open`, or carried from an earlier clause),
    /// [`ANYWHERE`] when it stands after it or is a DE/NL clause negation
    /// (`Tür nicht öffnen` = `Öffnen Sie die Tür nicht`); 0 otherwise.
    anchor: Vec<u8>,
}

impl Clauses {
    fn of(text: &str) -> Clauses {
        let mut c = Clauses::default();
        let mut carry = 0u16;
        for clause in clauses(text) {
            let start = c.words.len();
            let mut pending = carry;
            let mut own = 0u16;
            // The last content word of this clause and whether it was the
            // word right before (filler aside).
            let mut last: Option<usize> = None;
            let mut adjacent = false;
            for w in clause {
                let n = negation(&w);
                let at = c.words.len();
                let mut head = 0;
                let mut anchor = 0;
                if n != 0 {
                    let repeat = adjacent && last.is_some_and(|j| c.head[j] & n != 0);
                    if !repeat {
                        pending |= n;
                        own |= n;
                    }
                    adjacent = false;
                } else if content_word(&w) {
                    head = pending;
                    if pending != 0 {
                        anchor = if pending & CLAUSE_NEGATIONS != 0 {
                            ANYWHERE
                        } else {
                            BEFORE
                        };
                    }
                    pending = 0;
                    own = 0;
                    last = Some(at);
                    adjacent = true;
                } else if !LEGEND_FILLER.contains(&w.as_str()) {
                    adjacent = false;
                }
                c.words.push(w);
                c.neg.push(n);
                c.head.push(head);
                c.anchor.push(anchor);
            }
            if own != 0 {
                match last {
                    Some(j) => {
                        c.head[j] |= own;
                        c.anchor[j] = ANYWHERE;
                    }
                    None => carry |= own,
                }
            }
            let whole = c.neg[start..].iter().fold(0, |a, b| a | b) & CLAUSE_NEGATIONS;
            if whole != 0 {
                for j in start..c.words.len() {
                    if content_word(&c.words[j]) {
                        c.head[j] |= whole;
                    }
                }
            }
            c.ranges.push(start..c.words.len());
        }
        c
    }

    /// Whether the label clauses `parts` (with the negation kinds `own`)
    /// stand here as printed text; see [`Grounder::prints_label`]. One
    /// label clause may stand anywhere in a page clause; several stand in
    /// as many consecutive page clauses, the first at the end of its page
    /// clause, the middle ones whole, the last at its start.
    fn prints(&self, parts: &[Vec<String>], own: u16) -> bool {
        let k = parts.len();
        // No page negation the label does not carry heads a matched word,
        // none stands before it in its first clause, and no DE/NL clause
        // negation stands in any clause it touches.
        let fits = |first: usize, lo: usize, hi: usize, last: usize| {
            let start = self.ranges[first].start;
            let end = self.ranges[last].end;
            self.neg[start..lo].iter().all(|&x| x == 0)
                && self.neg[hi..end].iter().all(|&x| x & CLAUSE_NEGATIONS == 0)
                && self.head[lo..hi].iter().all(|&h| h & !own == 0)
        };
        if k == 1 {
            let words = &parts[0];
            let n = words.len();
            return self.ranges.iter().enumerate().any(|(c, r)| {
                r.len() >= n
                    && (r.start..=r.end - n)
                        .any(|s| self.words[s..s + n] == words[..] && fits(c, s, s + n, c))
            });
        }
        (0..self.ranges.len().saturating_sub(k - 1)).any(|c| {
            let first = &self.ranges[c];
            let last = &self.ranges[c + k - 1];
            let (head, tail) = (&parts[0], &parts[k - 1]);
            first.len() >= head.len()
                && last.len() >= tail.len()
                && self.words[first.end - head.len()..first.end] == head[..]
                && (1..k - 1).all(|i| self.words[self.ranges[c + i].clone()] == parts[i][..])
                && self.words[last.start..last.start + tail.len()] == tail[..]
                && fits(
                    c,
                    first.end - head.len(),
                    last.start + tail.len(),
                    c + k - 1,
                )
        })
    }

    /// The negation kinds of all words.
    fn negations(&self) -> u16 {
        self.neg.iter().fold(0, |a, b| a | b)
    }

    /// The page negations from word `lo` to `hi` and up to two words
    /// before `lo` in its clause (filler words not counted).
    fn negations_near(&self, lo: usize, hi: usize) -> u16 {
        let clause_start = self
            .ranges
            .iter()
            .find(|r| r.contains(&lo))
            .map_or(0, |r| r.start);
        let mut before = lo;
        let mut taken = 0;
        while before > clause_start && taken < 2 {
            before -= 1;
            taken += usize::from(!LEGEND_FILLER.contains(&self.words[before].as_str()));
        }
        self.neg[before..=hi].iter().fold(0, |a, b| a | b)
    }

    /// Whether the meaning words `toks` (with the meaning's negation kinds
    /// `negs`) stand in this segment of the page; see
    /// [`Grounder::uses_page_words`].
    fn holds(&self, toks: &[MeaningWord], negs: u16) -> bool {
        // Every content word must be here at all (cheap on long OCR lines).
        if !toks.iter().all(|t| self.words.contains(&t.word)) {
            return false;
        }
        // Any order within one clause without a negation.
        let free = |r: &std::ops::Range<usize>| {
            self.neg[r.clone()].iter().all(|&n| n == 0)
                && self.head[r.clone()].iter().all(|&h| h == 0)
        };
        if negs == 0
            && self
                .ranges
                .iter()
                .any(|r| free(r) && toks.iter().all(|t| self.words[r.clone()].contains(&t.word)))
        {
            return true;
        }
        // Otherwise in page order, each word negated as on the page, and
        // no other page negation in the span or just before it.
        let mut from = 0;
        while let Some(at) = self.place(toks, from) {
            let lo = at.iter().copied().min().unwrap_or(0);
            let hi = at.iter().copied().max().unwrap_or(0);
            if self.negations_near(lo, hi) & !negs == 0 {
                return true;
            }
            from = from.max(lo) + 1;
        }
        false
    }

    /// Where the meaning words `toks` stand in page order, the first one
    /// at `from` or later: a word not in a negated run at the first fitting
    /// place after the word before; a negated run (the meaning's first
    /// negated word and the words after it in its clause) within one page
    /// clause, see [`Clauses::place_run`]. Words match when they are the
    /// same and negated by the same kinds.
    fn place(&self, toks: &[MeaningWord], from: usize) -> Option<Vec<usize>> {
        let mut next = from;
        let mut out = Vec::with_capacity(toks.len());
        // The page clause of the meaning clause being placed: the words of
        // one meaning clause stand in one page clause (`Entrée d'eau
        // froide` is not on `Entrée d'eau chaude – sortie d'eau froide`).
        let mut fixed: Option<(usize, usize)> = None;
        let mut i = 0;
        while i < toks.len() {
            let t = &toks[i];
            let within = fixed.filter(|&(mc, _)| mc == t.clause).map(|(_, pc)| pc);
            // The next meaning clause goes on in the same page clause or the
            // next one with content words (`Red light – ready` is not on `Red
            // light – fault – green light – ready`).
            let last_pc = within.or_else(|| fixed.map(|(_, pc)| self.next_content_clause(pc)));
            let Some(run) = t.run else {
                let end = last_pc.map_or(self.words.len(), |pc| self.ranges[pc].end);
                let p = (next..end).find(|&p| self.words[p] == t.word && self.head[p] == t.head)?;
                fixed = Some((t.clause, within.unwrap_or_else(|| self.clause_at(p))));
                out.push(p);
                next = p + 1;
                i += 1;
                continue;
            };
            let end = toks[i..]
                .iter()
                .position(|t| t.run != Some(run))
                .map_or(toks.len(), |d| i + d);
            let group = &toks[i..end];
            let (ri, (at, after)) = (0..self.ranges.len())
                .filter(|&ri| {
                    self.ranges[ri].end > next
                        && within.is_none_or(|pc| pc == ri)
                        && last_pc.is_none_or(|pc| ri <= pc)
                })
                .find_map(|ri| Some((ri, self.place_run(group, ri, next)?)))?;
            fixed = Some((t.clause, ri));
            out.extend(at);
            next = after;
            i = end;
        }
        Some(out)
    }

    /// The first page clause after clause `pc` with a content word (the
    /// last clause when there is none).
    fn next_content_clause(&self, pc: usize) -> usize {
        (pc + 1..self.ranges.len())
            .find(|&c| self.ranges[c].clone().any(|q| content_word(&self.words[q])))
            .unwrap_or(self.ranges.len().saturating_sub(1).max(pc))
    }

    /// The index of the page clause of word `p`.
    fn clause_at(&self, p: usize) -> usize {
        self.ranges.partition_point(|r| r.end <= p)
    }

    /// The last content word of the page clause `r`.
    fn last_content(&self, r: &std::ops::Range<usize>) -> Option<usize> {
        r.clone().rev().find(|&q| content_word(&self.words[q]))
    }

    /// [`Clauses::place`] for one negated run in the page clause `ri`.
    /// Words that a negation heads directly (anchors) may stand anywhere in
    /// the clause when the meaning's negation stands after them or is a
    /// DE/NL clause negation (`Tür nicht öffnen` = `Öffnen Sie die Tür
    /// nicht`); after a negation that stands before its word (`Do not pull
    /// the plug`), the words after it must stand after the matched page
    /// word, with that word not repeated in between (`Do not pull the cable
    /// and pull the plug` is not `Do not pull the plug`). Such words may
    /// go on in one of the next two clauses, starting at its first content
    /// word, when the anchor ends its page clause (`Do not use, under any
    /// circumstances, hot water` = `Do not use hot water`). Other words
    /// stand in order.
    fn place_run(
        &self,
        group: &[MeaningWord],
        ri: usize,
        next: usize,
    ) -> Option<(Vec<usize>, usize)> {
        let r = &self.ranges[ri];
        let mut at = Vec::with_capacity(group.len());
        let mut p = next.max(r.start);
        let mut k = 0;
        while k < group.len() {
            let t = &group[k];
            let same = |q: &usize| self.words[*q] == t.word && self.head[*q] == t.head;
            if t.anchor == 0 {
                let q = (p..r.end).find(same)?;
                at.push(q);
                p = q + 1;
                k += 1;
                continue;
            }
            let rest_end = group[k + 1..]
                .iter()
                .position(|t| t.anchor != 0)
                .map_or(group.len(), |d| k + 1 + d);
            let rest = &group[k + 1..rest_end];
            let mut found = None;
            for a in r.clone().filter(same) {
                if t.anchor != BEFORE {
                    if let Some(qs) = self.in_order(rest, p, r.end, None) {
                        found = Some((a, qs));
                        break;
                    }
                    continue;
                }
                let from = p.max(a + 1);
                if let Some(qs) = self.in_order(rest, from, r.end, Some(a)) {
                    found = Some((a, qs));
                    break;
                }
                // Into a later clause, for the last words of the run.
                if rest_end == group.len() && !rest.is_empty() && self.last_content(r) == Some(a) {
                    let later = (ri + 1..(ri + 3).min(self.ranges.len())).find_map(|cj| {
                        let c = &self.ranges[cj];
                        let first = c.clone().find(|&q| content_word(&self.words[q]))?;
                        self.in_order(rest, first, c.end, Some(a))
                            .filter(|qs| qs.first() == Some(&first))
                    });
                    if let Some(qs) = later {
                        found = Some((a, qs));
                        break;
                    }
                }
            }
            let (a, qs) = found?;
            at.push(a);
            if let Some(&q) = qs.last() {
                p = p.max(q + 1);
            } else if t.anchor == BEFORE {
                p = p.max(a + 1);
            }
            at.extend(qs);
            k = rest_end;
        }
        Some((at, p))
    }

    /// The page places of `toks` in order from `from` to `end`, or `None`.
    /// With `anchor`, the page word there must not stand again, negated
    /// otherwise, before the last of them.
    fn in_order(
        &self,
        toks: &[MeaningWord],
        from: usize,
        end: usize,
        anchor: Option<usize>,
    ) -> Option<Vec<usize>> {
        let mut out = Vec::with_capacity(toks.len());
        let mut p = from;
        for t in toks {
            let q = (p..end).find(|&q| self.words[q] == t.word && self.head[q] == t.head)?;
            out.push(q);
            p = q + 1;
        }
        if let (Some(a), Some(&last)) = (anchor, out.last())
            && (a + 1..last).any(|q| self.words[q] == self.words[a] && self.head[q] != self.head[a])
        {
            return None;
        }
        Some(out)
    }
}

/// A content word of a legend meaning, with the negation kinds heading
/// it, inside a negated run the index of the run's first negated word, and
/// how a negation heads it directly ([`Clauses::anchor`]).
#[derive(Debug, Clone)]
struct MeaningWord {
    word: String,
    head: u16,
    run: Option<usize>,
    anchor: u8,
    /// The index of its clause in the meaning.
    clause: usize,
}

/// English contractions with `n't` (folded to `… t`): the part before
/// `t` and the verb it stands for.
const NT_FORMS: &[(&str, &str)] = &[
    ("can", "can"),
    ("won", "will"),
    ("don", "do"),
    ("doesn", "does"),
    ("didn", "did"),
    ("isn", "is"),
    ("aren", "are"),
    ("wasn", "was"),
    ("weren", "were"),
    ("hasn", "has"),
    ("haven", "have"),
    ("hadn", "had"),
    ("couldn", "could"),
    ("shouldn", "should"),
    ("wouldn", "would"),
    ("mustn", "must"),
    ("needn", "need"),
];

/// The [`fold`]ed words of `text` for comparing legend meanings, with
/// English negations written one way: `cannot`, `can't` and `cant` are
/// `can not`, `doesn't` and `doesnt` are `does not`, `won't` and `wont`
/// are `will not`.
fn legend_words(text: &str) -> Vec<String> {
    let f = fold(text);
    let mut out: Vec<String> = Vec::new();
    for w in f.split(' ').filter(|w| !w.is_empty()) {
        if w == "cannot" {
            out.extend(["can".to_owned(), "not".to_owned()]);
            continue;
        }
        // Written without the apostrophe: `dont`, `cant`, `isnt`.
        if let Some((_, verb)) = w
            .strip_suffix('t')
            .and_then(|c| NT_FORMS.iter().find(|(f, _)| *f == c))
        {
            out.extend([(*verb).to_owned(), "not".to_owned()]);
            continue;
        }
        if w == "t"
            && let Some(prev) = out.last_mut()
            && let Some((_, verb)) = NT_FORMS.iter().find(|(c, _)| c == prev)
        {
            *prev = (*verb).to_owned();
            out.push("not".to_owned());
            continue;
        }
        out.push(w.to_owned());
    }
    out
}

fn stop_word(w: &str) -> bool {
    let lower = w.to_lowercase();
    STOP_WORDS.iter().any(|l| l.contains(&lower.as_str()))
        || STOP_PREFIXES.contains(&w.to_uppercase().as_str())
}

/// One part of an error word (lower-case): an [`ERROR_WORDS`] entry, a
/// compound starting with an [`ERROR_STEMS`] entry or ending with an
/// [`ERROR_ENDS`] entry, or an error word with `nummer` behind it
/// (`Errornummer`).
fn error_part(p: &str) -> bool {
    ERROR_WORDS.contains(&p)
        || ERROR_STEMS.iter().any(|s| p.starts_with(s))
        || ERROR_ENDS.iter().any(|e| p.ends_with(e))
        || p.strip_suffix("nummer")
            .is_some_and(|stem| !stem.is_empty() && error_part(stem))
}

/// An error word: a word without digits with an error part, alone or in a
/// hyphenated word (`Error`, `Fehlermeldung`, `Error-Code`, `E-Code`).
fn error_word(w: &str) -> bool {
    !has_digit(w)
        && w.to_lowercase()
            .split(is_minus)
            .any(|p| !p.is_empty() && error_part(p))
}

/// Warning words: they pair like error words, but not behind a `:`
/// (`Warning: 230 V` is a warning about 230 V, not warning number 230).
/// Alarm words ([`ALARM_WORDS`]) take a dash (`Alarm—24`); the others do
/// not (`Warning — 230 V only`).
const WARNING_WORDS: &[&str] = &[
    "alarm",
    "alert",
    "warning",
    "warnung",
    "alarme",
    "avertissement",
    "allarme",
    "avviso",
    "waarschuwing",
];

/// The warning words that pair across a dash: `Alarm—24`, `Alarme – 5`.
const ALARM_WORDS: &[&str] = &["alarm", "alert", "alarme", "allarme"];

/// Whether every part of `w` is in `list` (a warning word and nothing
/// else, with no error part besides).
fn only_of(w: &str, list: &[&str]) -> bool {
    w.to_lowercase()
        .split(is_minus)
        .filter(|p| !p.is_empty())
        .all(|p| list.contains(&p))
}

/// A warning word and nothing else (no error part besides).
fn warning_only(w: &str) -> bool {
    only_of(w, WARNING_WORDS)
}

/// An error word that is written as an abbreviation with a `.`: `Err. 5`,
/// `Fehler-Nr. 5`, `Error-No. 5`.
fn abbreviated(w: &str) -> bool {
    let lower = w.to_lowercase();
    lower == "err"
        || lower
            .rsplit(is_minus)
            .next()
            .is_some_and(|last| lower.contains(is_minus) && NUMBER_WORDS.contains(&last))
}

/// Opening brackets and quotes before a number, and `=`: `Error (24)`,
/// `Error [24]`, `Error {24}`, `Error <24>`, `Error "24"`, `Code #24`,
/// `Code=24`, `Error 「24」`.
fn opener(c: char) -> bool {
    matches!(
        c,
        '#' | '('
            | '['
            | '{'
            | '<'
            | '='
            | '"'
            | '\''
            | '“'
            | '„'
            | '«'
            | '‘'
            | '‹'
            | '‚'
            | '「'
            | '『'
            | '【'
            | '〔'
            | '（'
    )
}

/// Arrows and marks that lead from an error word to its number besides
/// the dashes: `Error › 24`, `Error→24`, `Error -> 24`, `Error ~ 24`.
fn leader(c: char) -> bool {
    is_minus(c)
        || code_mark(c) && c != ':'
        || matches!(
            c,
            '›' | '»' | '>' | '→' | '⇒' | '⟶' | '➔' | '➜' | '▶' | '►' | '|'
        )
}

/// What may stand between an error word and its number, blanks aside:
/// nothing, an opening bracket or quote, `#` (`Error (24)`, `Error [24]`,
/// `Error "24"`, `Code #24`), and a `.` after an abbreviation first
/// (`Err. 5`, `Fehler-Nr. 5`, `Err.—5`). Error words that are not warning
/// words (`colon`) also allow a `:` (`Error: 24`, `Error: #24`), and those
/// and alarm words (`dash`) any number of dashes or arrows (`Error – 24`,
/// `Error→24`, `Code–#24`, `Alarm—24`, `Error – – – 24`) before or after
/// the openers. At most two openers (`Error (#24)`, `Error #—24`).
fn error_gap(gap: &str, dot: bool, colon: bool, dash: bool) -> bool {
    let rest: String = gap.chars().filter(|c| !c.is_whitespace()).collect();
    let mut rest = rest.as_str();
    if dot {
        rest = rest.strip_prefix('.').unwrap_or(rest);
    }
    if let Some(r) = rest.strip_prefix(':') {
        if !colon {
            return false;
        }
        rest = r;
    }
    rest.chars().filter(|&c| opener(c)).count() <= 2
        && rest.chars().all(|c| opener(c) || dash && leader(c))
}

/// A word for "number" between an error word and its number, and the gap
/// it allows before the number (`Nr. 24`, `n° 24`, `n. 24`, `number 24`).
fn number_link(w: &Word, gap: &str) -> bool {
    let lower = w.text.to_lowercase();
    if !NUMBER_WORDS.contains(&lower.as_str()) {
        return false;
    }
    let rest: String = gap.chars().filter(|c| !c.is_whitespace()).collect();
    if lower == "n" {
        return matches!(rest.as_str(), "°" | ".");
    }
    matches!(rest.as_str(), "" | "." | ":" | "#" | "°")
}

/// A word of one to four letters that is not a stop word.
fn short_prefix(w: &str) -> bool {
    (1..=4).contains(&w.chars().count()) && w.chars().all(char::is_alphabetic) && !stop_word(w)
}

/// A word that is a number (it starts with a digit, or a sign and a digit:
/// `24`, `2.30`, `230V`, `-5`).
fn number_word(w: &str) -> bool {
    let mut cs = w.chars();
    match cs.next() {
        Some(c) if c.is_numeric() => true,
        Some(c) if is_minus(c) => cs.next().is_some_and(char::is_numeric),
        _ => false,
    }
}

/// A gap that does not separate a unit from the number before it: blanks
/// and unit symbols only (`230 V`, `40 °C`, `50 %`), no punctuation.
fn attached(gap: &str) -> bool {
    gap.chars()
        .all(|c| c.is_whitespace() || matches!(c, '°' | '%' | '‰' | '\'' | '′' | '″' | '"'))
}

/// A gap of dashes and blanks (` – `, ` —`, ` -- `, ` —— `), as between
/// `F – 24`: repeated dashes count as one.
fn dash_gap(gap: &str) -> bool {
    let mut cs = gap.chars().filter(|c| !c.is_whitespace()).peekable();
    cs.peek().is_some() && cs.all(|c| is_minus(c) || matches!(c, '\u{2E3A}' | '\u{2E3B}'))
}

fn blank(gap: &str) -> bool {
    !gap.is_empty() && gap.chars().all(char::is_whitespace)
}

/// What kind of pair `ws[i]` and `ws[i + 1]` form, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pair {
    /// A short code prefix and a number (`F 24`).
    Code,
    /// An error word and a number (`Error 24`).
    Error,
}

/// What kind of pair starts at `ws[i]`, if any, and the index of its
/// number.
fn pair_at(ws: &[Word], i: usize) -> Option<(Pair, usize)> {
    let (w, next) = (&ws[i], ws.get(i + 1)?);
    if error_word(&w.text) {
        // `Error 24`, `Error: 24`, `Code #24`, `Err. 5`, `error (24)`.
        let dot = abbreviated(&w.text);
        let colon = !warning_only(&w.text);
        let dash = colon || only_of(&w.text, ALARM_WORDS);
        if number_word(&next.text) && error_gap(&next.gap, dot, colon, dash) {
            return Some((Pair::Error, i + 1));
        }
        // `Fehler Nr. 24`, `Error no. 24`, `error number 24`.
        let num = ws.get(i + 2)?;
        let ok = error_gap(&next.gap, false, colon, dash)
            && number_link(next, &num.gap)
            && number_word(&num.text);
        return ok.then_some((Pair::Error, i + 2));
    }
    if !number_word(&next.text) {
        return None;
    }
    let after_number = i > 0 && number_word(&ws[i - 1].text) && attached(&w.gap);
    // Italian `e` ("and") before a quantity: `acqua e 1 bustina`.
    let conjunction = w.text == "e"
        && ws
            .get(i + 2)
            .is_some_and(|u| attached(&u.gap) && unit_word(&u.text));
    // A code prefix before a spaced dash (`F – 24`, `F —24`, `UL — 5`,
    // `F -- 24`), or capitals before a mark (`F#24`, `F (24)`, `F : 24`).
    // Not a one- or two-letter word before a quantity with its unit
    // (`Programme A (40 °C)`, `Section A (5 parts)`, `In – 2 hours`).
    let quantity = w.text.chars().count() <= 2
        && unit_after(ws, i + 1)
        && prose_prefix(&w.text, i.checked_sub(1).map(|p| &ws[p]), &w.gap);
    let dashed = (code_run(&w.text) && dash_gap(&next.gap)
        || capital_prefix(&w.text) && capital_gap(&next.gap))
        && !quantity;
    ((short_prefix(&w.text) && blank(&next.gap) || dashed) && !after_number && !conjunction)
        .then_some((Pair::Code, i + 1))
}

/// Measures and counted things that follow a quantity (`1 bustina`,
/// `2 tablets`, `5 ml`), lower-case, EN/DE/FR/IT/NL.
const UNIT_WORDS: &[&str] = &[
    "l",
    "ml",
    "cl",
    "dl",
    "g",
    "kg",
    "mg",
    "cm",
    "mm",
    "m",
    "h",
    "min",
    "s",
    "sec",
    "std",
    "ore",
    "bustina",
    "bustine",
    "pastiglia",
    "pastiglie",
    "compressa",
    "compresse",
    "tazza",
    "tazze",
    "litro",
    "litri",
    "minuto",
    "minuti",
    "secondi",
    "grammi",
    "tablet",
    "tablets",
    "sachet",
    "sachets",
    "cup",
    "cups",
    "litre",
    "litres",
    "liter",
    "liters",
    "minute",
    "minutes",
    "hours",
    "seconds",
    "tablette",
    "tabletten",
    "beutel",
    "tasse",
    "tassen",
    "minuten",
    "stunden",
    "sekunden",
    "pastille",
    "pastilles",
    "heures",
    "dose",
    "doses",
    "dosi",
    "zakje",
    "zakjes",
    "kopje",
    "kopjes",
    "tabs",
    "uur",
    "hrs",
    "mins",
    "rpm",
    "kw",
    "bar",
    "part",
    "parts",
    "piece",
    "pieces",
    "teile",
    "stück",
    "pezzi",
    "parti",
    "parties",
    "delen",
];

fn unit_word(w: &str) -> bool {
    UNIT_WORDS.contains(&w.to_lowercase().as_str())
}

/// A number written in groups of three digits with spaces (`1 400`,
/// `1 400 000`; thin and no-break spaces are spaces after NFKC) that starts
/// at `ws[i]`: the index of its last group.
fn spaced_groups(ws: &[Word], i: usize) -> Option<usize> {
    let digits = |t: &str| t.chars().all(char::is_numeric);
    let first = ws[i].text.as_str();
    let unsigned = first.strip_prefix(is_minus).unwrap_or(first);
    if !(1..=3).contains(&unsigned.chars().count()) || !digits(unsigned) {
        return None;
    }
    let mut last = i;
    while let Some(w) = ws.get(last + 1) {
        if w.gap != " " || w.text.chars().count() != 3 || !digits(&w.text) {
            break;
        }
        last += 1;
    }
    (last > i).then_some(last)
}

/// `key` with digit groups of three joined (`1.400` → `1400`,
/// `10.000-20.000` → `10000-20000`), or `None` if it has none. A run of
/// digits and `.` counts only if every group after the first has exactly
/// three digits and the first one to three: `1.5` and `2.30` stay.
fn ungroup(key: &str) -> Option<String> {
    let mut out = String::new();
    let mut run = String::new();
    let mut changed = false;
    let mut flush = |run: &mut String, out: &mut String| {
        let groups: Vec<&str> = run.split('.').collect();
        let grouped = groups.len() > 1
            && (1..=3).contains(&groups[0].chars().count())
            && groups[1..].iter().all(|g| g.chars().count() == 3)
            && groups.iter().all(|g| g.chars().all(char::is_numeric));
        if grouped {
            changed = true;
            out.extend(groups);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in key.chars() {
        if c.is_numeric() || c == '.' {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    changed.then_some(out)
}

/// A claim of a text: as written, its key and how else it may be
/// grounded.
#[derive(Debug, Clone)]
struct Claim {
    shown: String,
    key: String,
    code: Option<String>,
    err: Option<String>,
    /// The key with digit groups joined (`1.400` → `1400`).
    ungrouped: Option<String>,
    /// For a number in spaced groups (`1 400`): the keys of its groups,
    /// which ground it when the page has all of them.
    groups: Vec<String>,
}

/// The claims of a (normalised) text.
fn claims(text: &str) -> Vec<Claim> {
    let ws = words(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < ws.len() {
        let w = &ws[i].text;
        if let Some((pair, j)) = pair_at(&ws, i) {
            let n = &ws[j].text;
            let joined = format!("{w}{n}");
            let k = key(w) + &key(n);
            let mut shown = w.clone();
            for x in &ws[i + 1..=j] {
                shown.push_str(&x.gap);
                shown.push_str(&x.text);
            }
            out.push(Claim {
                shown,
                code: code_key(&joined, &k),
                err: (pair == Pair::Error).then(|| err_key(n)).flatten(),
                ungrouped: ungroup(&k),
                groups: Vec::new(),
                key: k,
            });
            i = j + 1;
            continue;
        }
        if let Some(j) = spaced_groups(&ws, i) {
            let groups: Vec<String> = ws[i..=j].iter().map(|x| key(&x.text)).collect();
            let shown: Vec<&str> = ws[i..=j].iter().map(|x| x.text.as_str()).collect();
            out.push(Claim {
                shown: shown.join(" "),
                key: groups.concat(),
                code: None,
                err: None,
                ungrouped: None,
                groups,
            });
            i = j + 1;
            continue;
        }
        if has_digit(w) {
            let k = key(w);
            out.push(Claim {
                shown: w.clone(),
                code: code_key(w, &k),
                err: None,
                ungrouped: ungroup(&k),
                groups: Vec::new(),
                key: k,
            });
        }
        i += 1;
    }
    out
}

impl Grounder {
    pub fn new(page_text: &str) -> Grounder {
        let page_text = nfkc(page_text);
        let mut keys = HashSet::new();
        let ws = words(&page_text);
        for w in &ws {
            let (k, numbers) = key_parts(&w.text);
            if let Some(code) = code_key(&w.text, &k) {
                keys.insert(format!("code:{code}"));
            }
            keys.extend(numbers);
            keys.insert(k);
        }
        // A unit after the number at `ws[i]`, if any (`230 V`, `40 °C`).
        let unit = |i: usize| {
            let b = ws.get(i + 1)?;
            let unit = b.text.chars().count() <= 3 && b.text.chars().all(char::is_alphabetic);
            (unit && attached(&b.gap)).then(|| key(&b.text))
        };
        for i in 0..ws.len().saturating_sub(1) {
            let a = &ws[i].text;
            // A quantity written in two words (`230 V`, `40 °C`).
            if has_digit(a)
                && let Some(u) = unit(i)
            {
                keys.insert(key(a) + &u);
            }
            // A number in spaced groups (`1 400`, `1 400 W`), as one word.
            if let Some(j) = spaced_groups(&ws, i) {
                let mut joined = key(a);
                for x in &ws[i + 1..=j] {
                    joined.push_str(&key(&x.text));
                    keys.insert(joined.clone());
                }
                if let Some(u) = unit(j) {
                    keys.insert(joined + &u);
                }
            }
            // A code written in two words, by the same rule as the claims.
            let Some((pair, j)) = pair_at(&ws, i) else {
                continue;
            };
            let b = &ws[j].text;
            let joined = format!("{a}{b}");
            let k = key(a) + &key(b);
            if let Some(code) = code_key(&joined, &k) {
                keys.insert(format!("code:{code}"));
            }
            if pair == Pair::Error
                && let Some(n) = err_key(b)
            {
                keys.insert(n);
            }
            keys.insert(k);
        }
        // Grouped numbers also stand for their digits (`1.400` for `1400`).
        let ungrouped: Vec<String> = keys.iter().filter_map(|k| ungroup(k)).collect();
        keys.extend(ungrouped);
        let segments = page_text
            .lines()
            .flat_map(sentences)
            .map(Clauses::of)
            .collect();
        Grounder {
            keys,
            segments,
            folded: format!(" {} ", fold(&page_text)),
            lower: page_text.to_lowercase(),
        }
    }

    /// Whether `text` uses the page's words, by the rule for figure legend
    /// meanings. Content words are all but the [`LEGEND_FILLER`] words,
    /// negations ([`negation`]) and numbers (numbers are claims, see
    /// [`Grounder::grounded`]): `Super freeze is disabled` needs
    /// `disabled`. They must all stand in one line or sentence of the page
    /// ([`Clauses`]), and
    /// * in any order (other words may stand between them) when they all
    ///   stand in one clause of the page that has no negation and `text`
    ///   has none: `Water pressure is low` matches `Low water pressure`,
    ///   and, the cost, `Lock the child` matches `Child lock`;
    /// * otherwise in page order (across `, ; :`, spaced dashes or with a
    ///   negation), the words of one clause of `text` within one page
    ///   clause, each word negated by the same kind of negation as on the
    ///   page, a negated word and the words after it in its clause within
    ///   one page clause ([`Clauses::place_run`]), and no other page
    ///   negation among the matched words or up to two words before them
    ///   in their clause (filler not counted). A DE/NL `nicht`/`niet`
    ///   negates its whole clause ([`CLAUSE_NEGATIONS`]): `Öffnen Sie die
    ///   Tür nicht während des Programms` is not `Öffnen Sie die Tür`, but
    ///   is `Tür nicht öffnen`.
    ///
    /// So `Pull the plug, not the cord` is not `Pull the cord, not the
    /// plug`, `Hot water inlet, cold water outlet` is not `Cold water
    /// inlet, hot water outlet`, `Open the door` is not `Do not open the
    /// door` nor `Do not, under any circumstances, open the door`, and
    /// `Child lock active` is not `Child lock not active`; but a negation
    /// in another clause does not count (`Cannot start: door open` has
    /// `Door open`), and `never` is `not` (see [`negation`]). A negation
    /// of `text` that negates no word fails. A text of filler words alone
    /// must be in one clause of the page as it is.
    pub fn uses_page_words(&self, text: &str) -> bool {
        let m = Clauses::of(text);
        let negs = m.negations();
        if negs & !m.head.iter().fold(0, |a, b| a | b) != 0 {
            return false;
        }
        let mut toks = Vec::new();
        for (clause, r) in m.ranges.iter().enumerate() {
            let mut run = None;
            for i in r.clone() {
                if !content_word(&m.words[i]) {
                    continue;
                }
                if m.head[i] != 0 && run.is_none() {
                    run = Some(i);
                }
                toks.push(MeaningWord {
                    word: m.words[i].clone(),
                    head: m.head[i],
                    run,
                    anchor: m.anchor[i],
                    clause,
                });
            }
        }
        if toks.is_empty() {
            let n = m.words.len();
            return n > 0
                && self.segments.iter().any(|seg| {
                    seg.ranges
                        .iter()
                        .any(|r| seg.words[r.clone()].windows(n).any(|w| w == m.words))
                });
        }
        self.segments.iter().any(|seg| seg.holds(&toks, negs))
    }

    /// Whether `label` is printed on the page as it is: readers
    /// see such a label of an unreviewed figure at once, so the test
    /// is stricter than [`Grounder::has_phrase`]. The label has at most
    /// [`MAX_PRINTED_LABEL_WORDS`] words (as [`legend_words`]: case,
    /// accents and English contractions aside), and its words stand
    /// together, in order, inside one line or sentence of the page, inside
    /// one clause of it unless the label itself is cut there the same way
    /// (`Fig. 3` on `Fig. 3: turn the filter`): never spliced across a
    /// line break, a sentence end, `, ; : ! ?`, a spaced dash or a
    /// [`CLAUSE_WORDS`] cut the label does not have. No page negation may apply
    /// to it that it does not carry itself: none earlier in its page
    /// clause, no DE/NL clause negation ([`CLAUSE_NEGATIONS`]) later in it,
    /// and none heading its words from elsewhere (carried from an earlier
    /// clause or standing after them). So `open the door` is not printed
    /// on `Do not open. The door is hot.`, nor `press START while hot` on
    /// `Never press START while hot`; `Do not touch` is printed on `Do not
    /// touch the glass`.
    pub fn prints_label(&self, label: &str) -> bool {
        let parts = clauses(&nfkc(label));
        let n: usize = parts.iter().map(Vec::len).sum();
        if n == 0 || n > MAX_PRINTED_LABEL_WORDS {
            return false;
        }
        let own = parts.iter().flatten().fold(0, |a, w| a | negation(w));
        self.segments.iter().any(|seg| seg.prints(&parts, own))
    }

    /// Whether `phrase` is written on the page, as whole words (case,
    /// accents and punctuation aside).
    pub fn has_phrase(&self, phrase: &str) -> bool {
        let f = fold(phrase);
        !f.is_empty() && self.folded.contains(&format!(" {f} "))
    }

    /// The claims of `text` that the page does not have.
    pub fn ungrounded(&self, text: &str) -> Vec<String> {
        let text = nfkc(text);
        let mut out = Vec::new();
        for claim in claims(&text) {
            let has = |k: &Option<String>| k.as_ref().is_some_and(|k| self.keys.contains(k));
            let code = claim.code.map(|c| format!("code:{c}"));
            let groups =
                !claim.groups.is_empty() && claim.groups.iter().all(|k| self.keys.contains(k));
            if !self.keys.contains(&claim.key)
                && !has(&code)
                && !has(&claim.err)
                && !has(&claim.ungrouped)
                && !groups
            {
                out.push(claim.shown);
            }
        }
        for url in urls(&text) {
            if !self.lower.contains(&url.to_lowercase()) {
                out.push(url);
            }
        }
        out
    }

    /// Whether every claim of `text` is on the page.
    pub fn grounded(&self, text: &str) -> bool {
        self.ungrounded(text).is_empty()
    }

    /// `text` without the sentences that fail the check, and how many
    /// were dropped.
    pub fn filter_sentences(&self, text: &str) -> (String, usize) {
        let mut kept = Vec::new();
        let mut dropped = 0;
        for s in sentences(text) {
            if self.grounded(s) {
                kept.push(s.trim());
            } else {
                dropped += 1;
            }
        }
        (kept.join(" "), dropped)
    }
}

/// Web addresses in `text` (`http…`, `www.…`).
fn urls(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| matches!(c, '(' | ')' | '"' | '\'' | ',' | ';' | '<' | '>'))
        })
        .map(|w| w.trim_end_matches(['.', '!', '?', ':']))
        .filter(|w| {
            let l = w.to_lowercase();
            l.starts_with("http://") || l.starts_with("https://") || l.starts_with("www.")
        })
        .map(str::to_owned)
        .collect()
}

/// Sentences of `text`: cut after `.`, `!` or `?` followed by a space
/// (so `1.5` stays whole), but not before a number (`Err. 5` stays one
/// claim).
pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    for (i, &(at, c)) in bytes.iter().enumerate() {
        let next_word = bytes[i + 1..].iter().find(|(_, n)| !n.is_whitespace());
        if matches!(c, '.' | '!' | '?')
            && bytes.get(i + 1).is_some_and(|(_, n)| n.is_whitespace())
            && !next_word.is_some_and(|(_, n)| n.is_numeric() || is_minus(*n))
        {
            let end = at + c.len_utf8();
            if !text[start..end].trim().is_empty() {
                out.push(&text[start..end]);
            }
            start = end;
        }
    }
    if !text[start..].trim().is_empty() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_numbers_must_be_on_the_page() {
        let g = Grounder::new(
            "Fault E-24: drain blocked. Use 1,5 l of water at 230 V. Spare part WM14T409. Code F 05.",
        );
        for ok in [
            "E24", "e24", "E-24", "1.5", "1,5", "230V", "230 V", "WM14T409", "F5", "F05", "24",
        ] {
            assert!(g.grounded(&format!("What does {ok} mean?")), "{ok}");
        }
        for bad in ["E99", "E25", "2", "WM14T408", "400 V"] {
            assert!(!g.grounded(&format!("What does {bad} mean?")), "{bad}");
        }
        assert!(g.grounded("How do I clean the filter?"));
        assert_eq!(g.ungrounded("E24 and E99 and E7"), ["E99", "E7"]);
    }

    #[test]
    fn unicode_forms_are_normalised_and_every_numeric_is_a_digit() {
        let g = Grounder::new("Fault E24: the drain is blocked.");
        // Full-width forms are their plain form after NFKC.
        assert!(!g.grounded("Ｅ９９ means the lid is open."));
        assert_eq!(g.ungrounded("Ｅ９９ and Ｅ２４"), ["E99"]);
        assert!(g.grounded("What does Ｅ２４ mean?"));
        // Arabic-Indic digits are digits: a claim the page does not have.
        assert!(!g.grounded("E٩٩ means the lid is open."));
        assert!(!g.grounded("Wait ٥ minutes."));
        // A full-width page grounds the plain form.
        let g = Grounder::new("Störung Ｆ０５: Pumpe blockiert.");
        assert!(g.grounded("F05 means the pump is blocked."));
        assert!(g.grounded("F5 means the pump is blocked."));
    }

    #[test]
    fn a_code_prefix_and_its_number_are_one_claim() {
        let g = Grounder::new(
            "Fault E24: the drain is blocked. Connect to 230 V. Made in 2024. Code F 05.",
        );
        // Split codes are one claim: the number alone on the page is not
        // enough.
        for bad in ["F 24", "E 230", "P 2024", "ERR 24", "F 2.30"] {
            assert!(!g.grounded(&format!("Code {bad} means stop.")), "{bad}");
        }
        // The same pair on the page, spaced or not, grounds it.
        for ok in ["E 24", "E24", "F 05", "F05", "F 5", "F5", "E-24"] {
            assert!(g.grounded(&format!("Code {ok} means stop.")), "{ok}");
        }
        let g = Grounder::new("Display F24 then E 230 and P2024.");
        for ok in ["F 24", "F24", "E 230", "E230", "P 2024", "P2024"] {
            assert!(g.grounded(&format!("Code {ok} shown.")), "{ok}");
        }
        // Ordinary words before a number are not code prefixes.
        let g = Grounder::new("Wait 5 minutes, then press 2 times. A 2 litre tank.");
        assert!(g.grounded("In 5 minutes it is done. A 2 litre tank, at 5 or in 2 steps."));
        assert!(g.grounded("I 5"));
    }

    #[test]
    fn code_prefixes_pair_in_any_case_and_error_words_at_any_length() {
        // A page with the number but no code.
        let g = Grounder::new("Let the machine rest for 24 hours before first use.");
        for bad in [
            "Error 24",
            "error 24",
            "ERROR 24",
            "Err 24",
            "err 24",
            "Code 24",
            "Fehler 24",
            "Störung 24",
            "Erreur 24",
            "Défaut 24",
            "Errore 24",
            "Guasto 24",
            "Storing 24",
            "Fout 24",
            "Fault 24",
            "e 24",
            "E 24",
            "Pr 24",
            "WM 24",
            "Error: 24",
            "Err. 24",
            "Code #24",
        ] {
            assert!(
                !g.grounded(&format!("{bad} means the drain is blocked.")),
                "{bad}"
            );
        }
        // Stop words and plain words are not prefixes.
        assert!(g.grounded("Wait 24 hours, or let it rest for 24 hours at 24 or in 24 steps."));
        assert!(g.grounded("Lassen Sie sie um 24 Uhr, je 24 Stunden, für 24 Stunden ruhen."));
        assert!(g.grounded("Laissez-la reposer à 24 heures, pendant 24 heures."));
        assert!(g.grounded("Lasciala riposare per 24 ore, dopo 24 ore. Laat het 24 uur rusten."));
        assert!(g.grounded("In step 24 it does 24 rounds."));

        // The same codes on the page ground them, in any case and spacing.
        let g = Grounder::new(
            "Error 24: drain blocked. Display e 7. WM 14T409 is the model. Err. 5 means a \
             leak. Fehler: 31 heißt Tür offen.",
        );
        for ok in [
            "Error 24",
            "error 24",
            "ERROR 24",
            "Error24",
            "e 7",
            "E 7",
            "E7",
            "e7",
            "E-7",
            "WM 14T409",
            "WM14T409",
            "Err. 5",
            "Err 5",
            "ERR5",
            "Fehler 31",
            "Fehler: 31",
        ] {
            assert!(g.grounded(&format!("{ok} is explained here.")), "{ok}");
        }
        // An error word grounds another error word with the same number
        // (the model writes in the household's languages).
        for ok in [
            "Fehler 24",
            "Störung 24",
            "Err 24",
            "Code 24",
            "Errore 05",
            "Error 31",
        ] {
            assert!(g.grounded(&format!("{ok} is explained here.")), "{ok}");
        }
        for bad in ["Error 25", "Fehler 7", "e 24", "E 31", "WM 14T408"] {
            assert!(!g.grounded(&format!("{bad} is explained here.")), "{bad}");
        }

        // Decision: an error word with a number is not grounded by a bare
        // letter code with that number (the display shows `E24`).
        let g = Grounder::new("E24 means the drain is blocked.");
        assert!(g.grounded("E24 means the drain is blocked."));
        assert!(g.grounded("E 24 and e-24 mean the drain is blocked."));
        assert!(!g.grounded("Error 24 means the drain is blocked."));
        assert!(!g.grounded("Fehler 24 bedeutet Abfluss verstopft."));
        // ... and `E24` is not grounded by `Error 24` either.
        let g = Grounder::new("Error 24 means the drain is blocked.");
        assert!(!g.grounded("E24 means the drain is blocked."));
    }

    #[test]
    fn a_sign_is_part_of_the_number() {
        let g = Grounder::new("Do not use below 5 °C.");
        assert!(g.grounded("Do not use below 5 °C."));
        for bad in ["-5 °C", "−5 °C", "-5°C", "(-5 °C)"] {
            assert!(!g.grounded(&format!("Do not use below {bad}.")), "{bad}");
        }
        let g = Grounder::new("Do not use below -5 °C or above 40 °C.");
        for ok in ["-5 °C", "−5 °C", "-5°C", "(-5 °C)", "40 °C"] {
            assert!(g.grounded(&format!("Do not use below {ok}.")), "{ok}");
        }
        assert!(!g.grounded("Do not use below 5 °C."));
        // Ranges and codes keep working.
        let g = Grounder::new("Wash at 20-40 °C. Fault E-24. Use 3 - 5 drops.");
        assert!(g.grounded("Wash at 20-40 °C, 20 or 40 °C. Fault E-24, E24, 24."));
        assert!(g.grounded("Use 3 - 5 drops, 3 to 5."));
        assert!(!g.grounded("Wash at -40 °C."));
        assert!(!g.grounded("Wash at 2040 °C."));
    }

    #[test]
    fn units_after_a_number_never_start_a_pair() {
        let g = Grounder::new(
            "Rated power 2000 W. Voltage 230 V. Frequency 50 Hz. Programmes: 40 °C and 60 °C.",
        );
        for ok in [
            "Rating: 2000 W, 230 V, 50 Hz.",
            "Rating: 2000 W 230 V 50 Hz.",
            "Rating 2000W, 230V, 50Hz.",
            "Use 40 °C, 60 °C.",
            "Use 40 °C 60 °C.",
            "Use 40°C or 60°C.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        // Pairs form across blanks only, not punctuation.
        let g = Grounder::new("Display F, 24 hours later. Code E; 5 times.");
        assert!(g.grounded("Then F, 24 hours. E; 5 times."));
        assert!(!g.grounded("Display F 24."));
        assert!(!g.grounded("Code E 5."));
        // The invented-code drops still hold.
        let g = Grounder::new("Connect to 230 V. Wait 24 hours. Made in 2024.");
        for bad in ["F 24", "E 230", "P 2024", "e 24", "Error 230", "Code 2024"] {
            assert!(!g.grounded(&format!("Code {bad} means stop.")), "{bad}");
            assert!(!g.grounded(&format!("Step 3: {bad} means stop.")), "{bad}");
        }
    }

    #[test]
    fn sentences_do_not_split_before_a_number() {
        let g = Grounder::new("Rest for 5 minutes.");
        let (s, n) = g.filter_sentences("Err. 5 means a leak. Rest for 5 minutes.");
        assert_eq!((s.as_str(), n), ("Rest for 5 minutes.", 1));
    }

    #[test]
    fn decimal_separators_are_kept() {
        let g = Grounder::new("Use 1,5 l of water. The timer shows 2.30 h. Fill 1.000 ml.");
        for ok in [
            "1,5 l", "1.5 l", "1.5", "2.30", "2,30 h", "1.000", "1,000", "1000",
        ] {
            assert!(g.grounded(&format!("Use {ok} now.")), "{ok}");
        }
        for bad in ["15 l", "15", "230", "23", "1.0", "2.3", "10.00", "100"] {
            assert!(!g.grounded(&format!("Use {bad} now.")), "{bad}");
        }
        let g = Grounder::new("Connect to 230 V, and use 15 l.");
        assert!(!g.grounded("The timer shows 2.30 h."));
        assert!(!g.grounded("Use 1,5 l."));
        assert!(g.grounded("Use 15 l at 230 V."));
        // Ranges and fractions keep their parts apart.
        let g = Grounder::new("Between 10-20 minutes, 2/3 full.");
        assert!(g.grounded("10-20 minutes, 2/3 full, 10 or 20, 2 or 3."));
        assert!(!g.grounded("1020 minutes"));
        assert!(!g.grounded("23 full"));
    }

    #[test]
    fn invented_web_addresses_are_claims_too() {
        let g = Grounder::new("Register at www.example.com/register to extend the warranty.");
        assert!(g.grounded("Register at www.example.com/register."));
        assert!(!g.grounded("Visit https://evil.example/now for help."));
    }

    #[test]
    fn failing_sentences_are_dropped_and_counted() {
        let g = Grounder::new("E24 means the drain is blocked. Clean it in 1.5 minutes.");
        let (s, n) = g.filter_sentences(
            "E24 means a blocked drain. E99 means the door is open! Cleaning takes 1.5 minutes.",
        );
        assert_eq!(s, "E24 means a blocked drain. Cleaning takes 1.5 minutes.");
        assert_eq!(n, 1);
        assert_eq!(g.filter_sentences("").0, "");
    }

    #[test]
    fn dashes_join_like_a_hyphen() {
        for (page, claim) in [
            ("Connect to 220–240 V only.", "Connect to 220-240 V only."),
            ("Connect to 220-240 V only.", "Connect to 220–240 V only."),
            ("Connect to 220—240 V only.", "Connect to 220‒240 V only."),
            ("Connect to 220−240 V only.", "Connect to 220‐240 V only."),
            ("Dry for 10–20 days.", "Dry for 10-20 days."),
            ("Dry for 10-20 days.", "Dry for 10–20 days."),
            ("Fault E–24.", "Fault E-24, E24."),
        ] {
            let g = Grounder::new(page);
            assert!(g.grounded(claim), "{page} / {claim}");
            // The parts of a range are on the page too.
            for part in claim
                .split(|c: char| !c.is_numeric())
                .filter(|p| !p.is_empty())
            {
                assert!(g.grounded(part), "{page} / {part}");
            }
        }
        // A range is still not its digits run together.
        let g = Grounder::new("Dry for 10–20 days.");
        assert!(!g.grounded("Dry for 1020 days."));
        // The leading sign holds for every minus and dash.
        let g = Grounder::new("Do not use below 5 °C.");
        for bad in ["−5 °C", "–5 °C", "-5 °C", "‐5 °C"] {
            assert!(!g.grounded(&format!("Do not use below {bad}.")), "{bad}");
        }
        let g = Grounder::new("Do not use below −5 °C.");
        assert!(!g.grounded("Do not use below 5 °C."));
        assert!(g.grounded("Do not use below -5 °C or –5 °C."));
    }

    /// The forms of an error claim that once passed.
    const ERROR_FORMS: &[&str] = &[
        "Fehler Nr. 24",
        "Fehler Nr 24",
        "Error no. 24",
        "Error No 24",
        "error number 24",
        "Erreur n° 24",
        "Erreur nº 24",
        "Erreur numéro 24",
        "Fehler Nummer 24",
        "Errore numero 24",
        "Error-Code 24",
        "Error‑Code 24",
        "E-Code 24",
        "Errorcode 24",
        "Fehlermeldung 24",
        "Fehlernummer 24",
        "Störmeldung 24",
        "Stoercode 24",
        "Foutmelding 24",
        "Erreurs 24",
        "Warning 24",
        "Warnung 24",
        "Avertissement 24",
        "Avviso 24",
        "Waarschuwing 24",
        "error (24)",
        "Fehler: Nr. 24",
    ];

    #[test]
    fn error_words_pair_across_number_words_compounds_and_brackets() {
        // A page with only a bare 24.
        let g = Grounder::new("Let the machine rest for 24 hours before first use.");
        for bad in ERROR_FORMS {
            assert!(
                !g.grounded(&format!("{bad} means the drain is blocked.")),
                "{bad}"
            );
            let (_, n) = g.filter_sentences(&format!("{bad} means a block. Rest 24 hours."));
            assert_eq!(n, 1, "{bad}");
        }
        // The same forms are kept when the page has an error word with 24,
        // in any of these forms (page-side pairing is symmetric).
        for page in [
            "Error 24: drain blocked.",
            "Fehler Nr. 24: Abfluss verstopft.",
            "Error no. 24: drain blocked.",
            "Fehlermeldung 24: Abfluss verstopft.",
            "Error-Code 24: drain blocked.",
            "Warning (24): drain blocked.",
            "Erreur n° 24 : vidange bouchée.",
        ] {
            let g = Grounder::new(page);
            for ok in ERROR_FORMS {
                assert!(
                    g.grounded(&format!("{ok} means the drain is blocked.")),
                    "{page} / {ok}"
                );
            }
            assert!(
                !g.grounded("Error no. 25 means the drain is blocked."),
                "{page}"
            );
            // Still not grounded by a bare letter code and vice versa.
            assert!(!g.grounded("E24 means the drain is blocked."), "{page}");
        }
        let g = Grounder::new("E24 means the drain is blocked.");
        assert!(!g.grounded("Fehler Nr. 24 bedeutet Abfluss verstopft."));
        assert!(!g.grounded("Error-Code 24 means the drain is blocked."));
        // A number word alone is no error word, and plain prose stays.
        let g = Grounder::new("Let the machine rest for 24 hours before first use.");
        assert!(g.grounded("There is no 24 hour limit, rest it for 24 hours."));
    }

    #[test]
    fn step_section_figure_words_and_months_are_not_prefixes() {
        let g = Grounder::new(
            "Step 3: open the lid (see Figure 7, Part 3). Printed May 2023. Mode 3 is eco. \
             Section 4, page 12, chapter 5.",
        );
        for ok in [
            "Stap 3",
            "Fase 3",
            "Schritt 3",
            "Étape 3",
            "Passo 3",
            "Modo 3",
            "Modus 3",
            "Bild 7",
            "Abb. 7",
            "Fig. 7",
            "Teil 3",
            "Deel 3",
            "Parte 3",
            "Mai 2023",
            "Mei 2023",
            "May 2023",
            "Mag 2023",
            "mai 2023",
            "Juni 3",
            "Okt 3",
            "Seite 12",
            "Kapitel 5",
            "Abschnitt 4",
            "Sept 4",
            "Dic 5",
            "Set 3",
            "Gen 3",
            "Ago 3",
            "Déc 4",
            "Avr 4",
        ] {
            assert!(g.grounded(&format!("{ok}: close it.")), "{ok}");
        }
        // The invented-code drops still hold.
        let g = Grounder::new("Step 3. Connect to 230 V. Wait 24 hours. Made in 2024.");
        for bad in [
            "F 24",
            "E 230",
            "P 2024",
            "e 24",
            "Error 230",
            "Code 2024",
            "Fehler Nr. 24",
        ] {
            for lead in ["Stap 3", "Bild 7", "Mai 2023", "Teil 3"] {
                assert!(
                    !g.grounded(&format!("{lead}: {bad} means stop.")),
                    "{lead} {bad}"
                );
            }
        }
    }

    #[test]
    fn grouped_digits_match_ungrouped() {
        let g = Grounder::new("Spin speed 1400 rpm. Rated power 2000 W. Drum 55 l.");
        for ok in [
            "1.400 U/min",
            "1,400 rpm",
            "1 400 rpm",
            "1\u{2009}400 rpm",
            "1\u{202F}400 rpm",
            "1\u{a0}400 rpm",
            "2.000 W",
            "2 000 W",
            "2000 W",
        ] {
            assert!(g.grounded(&format!("Up to {ok}.")), "{ok}");
        }
        for bad in [
            "1.401 U/min",
            "14.00 rpm",
            "140 rpm",
            "1 40 rpm",
            "2.00 W",
            "1 4000",
        ] {
            assert!(!g.grounded(&format!("Up to {bad}.")), "{bad}");
        }
        // And the other way round.
        for page in [
            "Spin speed 1.400 U/min.",
            "Spin speed 1 400 rpm.",
            "Spin 1,400 rpm.",
        ] {
            let g = Grounder::new(page);
            for ok in ["1400 rpm", "1.400 U/min", "1 400 rpm", "1400"] {
                assert!(g.grounded(&format!("Up to {ok}.")), "{page} / {ok}");
            }
            assert!(!g.grounded("Up to 1500 rpm."), "{page}");
        }
        let g = Grounder::new("Rated power 2 000 W, 10.000-20.000 cycles.");
        assert!(g.grounded("2000 W, 2000W, 2.000 W, 10000-20000 cycles."));
        // A spaced group never hides the numbers it is made of.
        let g = Grounder::new("Step 1 400 ml of water.");
        assert!(g.grounded("Step 1: add 400 ml, that is 1 400."));
        // Decimals stay distinct.
        let g = Grounder::new("Use 1,5 l of water.");
        assert!(!g.grounded("Use 15 l of water."));
        let g = Grounder::new("Use 15 l of water.");
        assert!(!g.grounded("Use 1,5 l of water."));
        assert!(!g.grounded("Use 1.5 l of water."));
    }

    /// An em dash is prose punctuation, and no range dash joins a
    /// digit to a word or a code range into one code.
    #[test]
    fn prose_dashes_and_code_ranges_do_not_join() {
        let g = Grounder::new(
            "E24 drain fault. Error F05 motor fault. C1 tank empty. Codes E10 to E24. \
             Synthetics 30–40 °C, 30 °C. Rated power 2000 W.",
        );
        for ok in [
            "E24—drain fault.",
            "Error F05—motor fault.",
            "Error F05–motor fault.",
            "C1—tank empty.",
            "Synthetics—30–40 °C.",
            "Synthetics–30 °C.",
            "Power—2000 W.",
            "The codes E10–E24 are listed.",
            "The codes E10—E24 are listed.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        // An em dash is never a sign: `—2000` is 2000.
        assert!(g.grounded("Rated power —2000 W."));
        // Ranges of digits still join (and stay distinct from their digits
        // run together), and a single-letter code still joins.
        let g = Grounder::new("Connect to 220–240 V. Fault E–24.");
        assert!(g.grounded("Connect to 220—240 V. Fault E-24."));
        assert!(!g.grounded("Connect to 220240 V."));
        // Invented codes next to a dash are still dropped.
        let g = Grounder::new("E24 drain fault.");
        assert!(!g.grounded("E25—drain fault."));
        assert!(!g.grounded("The codes E10–E24 are listed."));
    }

    /// `:` pairs only core error and code words with a number,
    /// not warning words.
    #[test]
    fn a_colon_pairs_error_words_but_not_warning_words() {
        let g = Grounder::new("WARNING! Only connect to 230 V. Error 7: lid open.");
        for ok in [
            "Warning: 230 V only.",
            "Warnung: 230 V.",
            "Avertissement : 230 V.",
            "Waarschuwing: 230 V.",
            "Error: 7 means the lid is open.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        // Without a colon a warning word still pairs (`Warning 24`).
        let g = Grounder::new("Let it rest for 24 hours.");
        assert!(!g.grounded("Warning 24 means a leak."));
        assert!(!g.grounded("Warning (24) means a leak."));
        assert!(!g.grounded("Error: 24 means a leak."));
        assert!(!g.grounded("Code: 24 means a leak."));
    }

    /// Short verbs and nouns before a quantity are not codes.
    #[test]
    fn more_short_words_are_not_prefixes() {
        let g = Grounder::new(
            "The gap must be 5 cm. Il fait 1,5 m. Meng 500 g bloem. Druk op knop 3. Acqua \
             e 1 bustina di detersivo. Ajoutez eau 2 fois. Zet 2 kopjes klaar.",
        );
        for ok in [
            "It must be 5 cm wide.",
            "Elle fait 1,5 m.",
            "Meng 500 g bloem.",
            "Druk op knop 3.",
            "Aggiungi acqua e 1 bustina.",
            "Ajoutez eau 2 fois.",
            "Zet 2 kopjes klaar.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        // A lower-case `e` before a plain number is still a code.
        let g = Grounder::new("Rest for 24 hours, then add 1 bustina.");
        assert!(!g.grounded("e 24 means the drain is blocked."));
        assert!(!g.grounded("Display e 1 is shown."));
        assert!(g.grounded("Aggiungi acqua e 1 bustina."));
    }

    /// The error forms that still passed.
    #[test]
    fn remaining_error_forms_pair() {
        let forms = [
            "Errore n. 5",
            "Fehler-Nr. 5",
            "Error-No. 5",
            "Error: #5",
            "Error \"5\"",
            "Error [5]",
            "Error – 5",
            "Error - 5",
            "Fehler „5“",
            "Erreur « 5 »",
        ];
        let g = Grounder::new("Use 5 tablets and wait.");
        for bad in forms {
            assert!(!g.grounded(&format!("{bad} means a leak.")), "{bad}");
        }
        let g = Grounder::new("Error 5: leak in the base.");
        for ok in forms {
            assert!(g.grounded(&format!("{ok} means a leak.")), "{ok}");
        }
        assert!(!g.grounded("Error [6] means a leak."));
    }

    /// A short letter run joins its number across any dash, and
    /// error words pair across `{`, `<` and `=`; digit-to-letter dashes
    /// still split. One table for every invented-code form found so far.
    #[test]
    fn invented_codes_never_ground_on_a_bare_number() {
        // Pages with only `E24` and bare numbers.
        let e24 = Grounder::new("E24 drain fault. Let it rest for 24 hours. Use 5 tablets.");
        let bare25 = Grounder::new("Let it rest for 25 hours.");
        let dropped: &[(&Grounder, &str)] = &[
            (&e24, "Code AB–24"),
            (&e24, "Code AB—24"),
            (&e24, "AB–24"),
            (&e24, "F—24"),
            (&e24, "F–24"),
            (&e24, "FE–24"),
            (&e24, "UL—5"),
            (&e24, "H—24"),
            (&e24, "H―24"),
            (&e24, "Error 24"),
            (&e24, "Fehler 24"),
            (&e24, "Errore n. 5"),
            (&e24, "Error—24"),
            (&e24, "Error: — 24"),
            (&e24, "Err–24"),
            (&bare25, "Error [25]"),
            (&bare25, "Error {25}"),
            (&bare25, "Error <25>"),
            (&bare25, "Error = 25"),
            (&bare25, "Error=25"),
            (&bare25, "Code=25"),
            (&bare25, "Code = 25"),
            (&bare25, "Fehler {25}"),
        ];
        for (g, bad) in dropped {
            assert!(!g.grounded(&format!("{bad} means a leak.")), "{bad}");
            let (_, n) = g.filter_sentences(&format!("{bad} means a leak. Rest a while."));
            assert_eq!(n, 1, "{bad}");
        }
        // Digit-to-letter dashes still split, and the real code grounds.
        let g = Grounder::new("E24 drain fault. Codes E10 to E24. F 24: filter.");
        for ok in [
            "E24—drain fault.",
            "E24–drain fault.",
            "The codes E10–E24 are listed.",
            "The codes E10—E24 are listed.",
            "E—24 is the drain fault.",
            "E–24 is the drain fault.",
            "F—24 is the filter.",
            "Synthetics—24 hours.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        // The page's own dash forms ground the spaced and joined forms.
        let g = Grounder::new("Code AB–24: pump. UL—5 rating. Error {25}: lid.");
        for ok in [
            "AB 24 is the pump.",
            "AB24.",
            "UL 5.",
            "Error 25 means the lid.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
    }

    /// Negations and polarity words carry meaning. Since r3,
    /// word order within a line or sentence does not count.
    #[test]
    fn page_words_keep_their_polarity() {
        let g = Grounder::new("Child lock\u{2026} Door locked. Low water pressure.");
        for bad in [
            "Child lock off",
            "Child lock on",
            "Door is not locked",
            "Door not locked",
            "Water pressure is not low",
            "Water pressure is low only",
            "No water pressure",
            "Low water mode",
        ] {
            assert!(!g.uses_page_words(bad), "{bad}");
        }
        for ok in [
            "Child lock",
            "Door locked",
            "Low water pressure",
            "The door is locked",
            "The child lock",
            "Low pressure",
            "low water",
            // Any order; the cost: `Lock the child`.
            "Water pressure is low",
            "Locked door",
            "Lock the child",
        ] {
            assert!(g.uses_page_words(ok), "{ok}");
        }
        // The same in the other household languages.
        let g = Grounder::new("Kindersicherung aktiv.\nTür verriegelt.\nSécurité enfant.");
        for bad in [
            "Kindersicherung nicht aktiv",
            "Kindersicherung aus",
            "Tür ist nicht verriegelt",
            "Keine Kindersicherung",
            "Pas de sécurité enfant",
            "Sécurité enfant non",
        ] {
            assert!(!g.uses_page_words(bad), "{bad}");
        }
        for ok in [
            "Die Kindersicherung ist aktiv",
            "Die Tür ist verriegelt",
            "La sécurité enfant",
        ] {
            assert!(g.uses_page_words(ok), "{ok}");
        }
        let g = Grounder::new("Kinderslot.\nDeur vergrendeld.\nBlocco bambini.");
        for bad in [
            "Kinderslot uit",
            "Deur niet vergrendeld",
            "Blocco bambini non",
        ] {
            assert!(!g.uses_page_words(bad), "{bad}");
        }
        for ok in ["De deur is vergrendeld", "Il blocco bambini"] {
            assert!(g.uses_page_words(ok), "{ok}");
        }
        // Content words of one meaning come from one line or sentence.
        let g = Grounder::new("Door open.\nLock active.");
        assert!(!g.uses_page_words("Door lock"));
        assert!(g.uses_page_words("The door is open"));
    }

    /// Prose before a dash and a number is not a code; invented
    /// codes still are.
    #[test]
    fn prose_before_a_dash_is_not_a_code_prefix() {
        let g = Grounder::new(
            "Let it rest for 24 hours. Load 7 kg, at most 9 kg. Spin speed 1400 rpm. \
             Use 5 tablets.",
        );
        for ok in [
            "Wait—24 hours.",
            "Wait – 24 hours.",
            "Load—7 kg.",
            "Max—9 kg.",
            "Spin—1400 rpm.",
            "Use—5 tablets.",
            "Up to—1400 rpm.",
            "Rest—24 hours.",
            "Cotton–7 kg.",
            "Dose—5 tablets.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        for bad in [
            "F—24",
            "f—24",
            "Wi—24",
            "FE–24",
            "UL—5",
            "H—24",
            "Code AB–24",
            "AB–24",
            "MAX—9",
        ] {
            assert!(!g.grounded(&format!("{bad} means a leak.")), "{bad}");
        }
        // The number must still be on the page.
        assert!(!g.grounded("Wait—25 hours."));
        assert!(!g.grounded("Max—8 kg."));
    }

    /// The invented-code forms that once passed.
    const SPACED_AND_MARKED: &[&str] = &[
        "F – 24",
        "F —24",
        "F — 24",
        "UL — 5",
        "F⸺24",
        "F ⸺ 24",
        "F⸻24",
        "F~24",
        "F_24",
        "F·24",
        "F:24",
        "Err.—24",
        "Err. – 24",
        "Code–#24",
        "Code – #24",
        "Error › 24",
        "Error→24",
        "Error -> 24",
        "Error » 24",
        "Error ~ 24",
        "Alarm—24",
        "Alarme – 24",
        "Allarme—24",
        "Malfunction 24",
        "Fault—24",
        "Défaut – 24",
        "Guasto→24",
        "Avaria 24",
        "Störmeldung—24",
        "Storing – 24",
        "Fehlfunktion 24",
        // P3-5r3/4.
        "F -- 24",
        "F--24",
        "F —— 24",
        "F : 24",
        "F· 24",
        "F · 24",
        "F#24",
        "F=24",
        "F (24)",
        "UL (24)",
        "Error – – – 24",
        "Error #—24",
        "Error (#24)",
        "Error 「24」",
        "Error『24』",
        "Ab – 24",
        "Er—24",
        "Ab—24",
    ];

    #[test]
    fn spaced_dashes_marks_and_arrows_pair_codes() {
        let g = Grounder::new("E24 drain fault. Let it rest for 24 hours. Use 5 tablets.");
        for bad in SPACED_AND_MARKED {
            assert!(!g.grounded(&format!("{bad} means a leak.")), "{bad}");
            let (_, n) = g.filter_sentences(&format!("{bad} means a leak. Rest a while."));
            assert_eq!(n, 1, "{bad}");
        }
        // The page's own code grounds every form of it.
        let g = Grounder::new("F24: filter. UL 5 rating. Error 24: leak.");
        for ok in [
            "F – 24", "F —24", "F⸺24", "F~24", "F_24", "F·24", "F:24", "UL — 5", "F -- 24", "F#24",
            "F (24)", "F : 24",
        ] {
            assert!(g.grounded(&format!("{ok} means a leak.")), "{ok}");
        }
        for ok in [
            "Err.—24",
            "Code–#24",
            "Error › 24",
            "Error→24",
            "Alarm—24",
            "Error (#24)",
            "Error 「24」",
            "Error – – – 24",
            "Error #—24",
        ] {
            assert!(g.grounded(&format!("{ok} means a leak.")), "{ok}");
        }
        // Warnings are still not numbered by a dash or a colon, and prose
        // marks after long words do not join.
        let g = Grounder::new("WARNING! Only connect to 230 V. Rinse 3 times.");
        for ok in [
            "Warning — 230 V only.",
            "Warning: 230 V only.",
            "Rinse: 3 times.",
            "Rinse~3 times.",
            "Note – 3 times.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
    }

    /// A meaning that leaves out a negation of the page drops,
    /// in every household language; one that keeps it stays.
    #[test]
    fn page_negations_must_be_kept() {
        type Case = (
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
        );
        let cases: &[Case] = &[
            (
                "Do not open the door during the spin cycle.",
                &["Open the door during the spin cycle", "Open the door"],
                &[
                    "Do not open the door during the spin cycle",
                    "Don't open the door during the spin cycle",
                    "Don\u{2019}t open the door",
                    "The door: do not open during the spin cycle",
                ],
            ),
            (
                "The door cannot be opened.",
                &["The door can be opened", "Door opened"],
                &["The door cannot be opened", "The door can't be opened"],
            ),
            (
                "Door can't be opened while hot.",
                &["Door can be opened while hot", "Door opened while hot"],
                &[
                    "Door cannot be opened while hot",
                    "Door can\u{2019}t be opened while hot",
                ],
            ),
            (
                "Child lock not active.",
                &["Child lock active", "Active child lock"],
                &["Child lock not active", "Child lock is not active"],
            ),
            (
                "Never use the oven without the tray.",
                &["Use the oven without the tray", "Oven without tray"],
                &["Never use the oven without the tray"],
            ),
            (
                "No detergent needed.",
                &["Detergent needed", "Needed detergent"],
                &["No detergent needed"],
            ),
            (
                "Tür während des Schleuderns nicht öffnen.",
                &["Tür während des Schleuderns öffnen", "Tür öffnen"],
                &[
                    "Tür während des Schleuderns nicht öffnen",
                    "Tür nicht öffnen",
                ],
            ),
            (
                "Kein Wasser im Gerät.",
                &["Wasser im Gerät", "Gerät Wasser"],
                &["Kein Wasser im Gerät", "Keine Wasser im Gerät"],
            ),
            (
                "Ne pas ouvrir la porte.",
                &["Ouvrir la porte", "La porte ouvrir"],
                &["Ne pas ouvrir la porte"],
            ),
            (
                "La porte n'est pas verrouillée.",
                &["La porte est verrouillée", "Porte verrouillée"],
                &[
                    "La porte n\u{2019}est pas verrouillée",
                    "Porte n'est pas verrouillée",
                ],
            ),
            (
                "Non aprire lo sportello.",
                &["Aprire lo sportello", "Sportello aprire"],
                &["Non aprire lo sportello"],
            ),
            (
                "Deur niet openen.",
                &["Deur openen", "Openen deur"],
                &["Deur niet openen", "Niet openen deur"],
            ),
            ("Geen water.", &["Water"], &["Geen water"]),
        ];
        for (page, bad, ok) in cases {
            let g = Grounder::new(page);
            for b in *bad {
                assert!(!g.uses_page_words(b), "{page} / {b}");
            }
            for o in *ok {
                assert!(g.uses_page_words(o), "{page} / {o}");
            }
        }
        // A negation away from the matched words does not count against
        // them, and the meaning's own negation must be near them.
        let g = Grounder::new("Open the door when the drum has stopped and no water is left.");
        assert!(g.uses_page_words("Open the door"));
        assert!(!g.uses_page_words("Do not open the door"));
    }

    /// A realistic legend set (washer, dishwasher, oven, fridge):
    /// each meaning says what its page says, often in another order.
    const LEGEND_SET: &[(&str, &str)] = &[
        (
            "Low water pressure. Check the tap.",
            "Water pressure is low",
        ),
        (
            "Delay start: the programme starts later.",
            "Starts the programme later",
        ),
        (
            "Eco programme: saves energy and water.",
            "Saves water and energy",
        ),
        (
            "Super freeze rapidly freezes fresh food.",
            "Freezes fresh food rapidly",
        ),
        ("Top and bottom heat.", "Bottom and top heat"),
        (
            "Extra rinse: an additional rinse cycle is added.",
            "Adds an additional rinse cycle",
        ),
        (
            "Extra rinse adds a rinse cycle.",
            "Adds an extra rinse cycle",
        ),
        ("Child lock active.", "Child lock is active"),
        ("Door locked.", "The door is locked"),
        ("Clean the filter.", "Filter needs cleaning"),
        ("Rinse aid empty. Refill the rinse aid.", "Refill rinse aid"),
        ("Salt container empty, refill salt.", "Salt empty"),
        (
            "Fan heating with circulating air.",
            "Circulating air fan heating",
        ),
        ("Grill with fan.", "Fan grill"),
        (
            "Defrost: thaws frozen food gently.",
            "Gently thaws frozen food",
        ),
        (
            "Pizza setting with bottom heat and fan.",
            "Bottom heat and fan for pizza",
        ),
        (
            "Quick wash for lightly soiled laundry.",
            "Lightly soiled laundry, quick wash",
        ),
        ("Spin speed can be reduced.", "Reduces the spin speed"),
        (
            "Temperature of the freezer compartment.",
            "Freezer compartment temperature",
        ),
        (
            "Holiday mode keeps the fridge closed at 15 °C.",
            "Holiday mode",
        ),
        ("Alarm sounds when the door is open.", "Door open alarm"),
        ("The door is open: alarm sounds.", "Alarm when door open"),
        (
            "Water tap closed or water supply interrupted.",
            "Water supply interrupted",
        ),
        (
            "Remaining time is shown in hours and minutes.",
            "Shows remaining time",
        ),
        (
            "Remaining time is shown in hours and minutes.",
            "Remaining time shown",
        ),
        ("Lamp: the oven light switches on.", "Oven light on"),
        (
            "Steam: adds steam during baking.",
            "Adds steam during baking",
        ),
        (
            "Pyrolytic self-cleaning of the oven cavity.",
            "Self-cleaning oven cavity",
        ),
        ("Dishes are dried with hot air.", "Hot air dries the dishes"),
        (
            "Intensive programme for heavily soiled pots.",
            "Heavily soiled pots, intensive programme",
        ),
        ("Half load: for a small number of dishes.", "Half load"),
        (
            "Fridge temperature too high.",
            "Temperature too high in the fridge",
        ),
        (
            "Energy saving mode reduces consumption.",
            "Reduces energy consumption",
        ),
        ("Drain pump blocked. Clean the pump.", "Pump blocked"),
        ("Wool programme washes wool by hand.", "Hand wash wool"),
        ("Cottons at 60 degrees.", "Cottons 60 degrees"),
        ("Ice maker on.", "Ice maker is on"),
        ("Filter must be replaced.", "Replace the filter"),
        ("Replace the filter.", "Filter replace"),
        ("Water softener setting.", "Setting of the water softener"),
        (
            "Fast heat-up preheats the oven quickly.",
            "Quickly preheats the oven",
        ),
        ("Keep warm keeps food warm.", "Keeps food warm"),
        ("Kindersicherung ist aktiv.", "Kindersicherung aktiv"),
        ("Tür ist verriegelt.", "Verriegelt ist die Tür"),
        ("Wasserdruck zu niedrig.", "Zu niedrig ist der Wasserdruck"),
        ("Sécurité enfant activée.", "Sécurité enfant"),
        ("Pression d'eau trop basse.", "Eau pression trop basse"),
        ("Sicurezza bambini attiva.", "Attiva sicurezza bambini"),
        ("Waterdruk te laag.", "Te laag waterdruk"),
        ("Kinderslot actief.", "Actief kinderslot"),
        (
            "Do not open the door during the spin cycle.",
            "Do not open the door",
        ),
        (
            "The door cannot be opened while hot.",
            "Door cannot be opened",
        ),
        ("No detergent needed.", "No detergent needed"),
    ];

    #[test]
    fn realistic_legends_use_page_words() {
        let dropped: Vec<&str> = LEGEND_SET
            .iter()
            .filter(|(page, meaning)| !Grounder::new(page).uses_page_words(meaning))
            .map(|(_, m)| *m)
            .collect();
        // 8 of 53 drop, each for a word the page writes in another form
        // or not at all (none for word order or clauses).
        assert_eq!(
            dropped,
            [
                "Adds an additional rinse cycle",
                "Filter needs cleaning",
                "Reduces the spin speed",
                "Alarm when door open",
                "Shows remaining time",
                "Hot air dries the dishes",
                "Hand wash wool",
                "Replace the filter",
            ]
        );
    }

    /// Across clauses or with a negation, words keep their page
    /// order and their negation, so roles cannot swap.
    #[test]
    fn legend_roles_do_not_swap_across_clauses() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "Always pull the plug, never the cable.",
                "Always pull the cable, never the plug",
                "Always pull the plug, never the cable",
            ),
            (
                "Pull the plug, not the cord.",
                "Pull the cord, not the plug",
                "Pull the plug, not the cord",
            ),
            (
                "Water on, door not locked.",
                "Water not on, door locked",
                "Water on, door not locked",
            ),
            (
                "Do not open the door, use the drain hose.",
                "Open the door, do not use the drain hose",
                "Do not open the door; use the drain hose",
            ),
            (
                "Hot water inlet, cold water outlet.",
                "Cold water inlet, hot water outlet",
                "Hot water inlet",
            ),
            (
                "Turn left to open, right to close.",
                "Turn right to open, left to close",
                "Turn left to open",
            ),
            (
                "Close the tap before you remove the hose.",
                "Remove the hose before you close the tap",
                "Close the tap before you remove the hose",
            ),
            (
                "Red light: fault, green light: ready.",
                "Green light: fault",
                "Green light: ready",
            ),
            (
                "Door locked? Water on.",
                "Door on? Water locked",
                "Water on",
            ),
            (
                "Do not, under any circumstances, open the door.",
                "Open the door",
                "Do not open the door",
            ),
            (
                "Pull the plug not the cord.",
                "Pull the cord not the plug",
                "Pull the plug",
            ),
            (
                "Do not put the hot pan on the cold plate.",
                "Do not put the cold pan on the hot plate",
                "Do not put the hot pan on the plate",
            ),
            (
                "Do not open the lid, open the door.",
                "Do not open the door",
                "Open the door",
            ),
            (
                "Öffnen Sie die Tür nicht.",
                "Öffnen Sie die Tür",
                "Öffnen Sie die Tür nicht",
            ),
            (
                "Vor dem Öffnen: Wasserhahn schließen, bevor Sie den Schlauch lösen.",
                "Schlauch lösen, bevor Sie den Wasserhahn schließen",
                "Wasserhahn schließen",
            ),
            (
                "Fermer le robinet avant de retirer le tuyau.",
                "Retirer le tuyau avant de fermer le robinet",
                "Fermer le robinet",
            ),
            (
                "Chiudere il rubinetto prima di staccare il tubo.",
                "Staccare il tubo prima di chiudere il rubinetto",
                "Chiudere il rubinetto",
            ),
            (
                "Kraan dichtdraaien voordat u de slang losmaakt.",
                "Slang losmaken voordat u de kraan dichtdraait",
                "Kraan dichtdraaien",
            ),
            // A dash with a blank on both sides ends a clause.
            (
                "Hot water inlet \u{2013} cold water outlet.",
                "Cold water inlet \u{2013} hot water outlet",
                "Hot water inlet",
            ),
            (
                "Hot water inlet - cold water outlet.",
                "Cold water inlet, hot water outlet",
                "Cold water outlet",
            ),
            (
                "Turn left to open \u{2013} right to close.",
                "Turn right to open",
                "Turn left to open",
            ),
            (
                "Turn left to open \u{2012} right to close.",
                "Turn right to open",
                "Right to close",
            ),
            (
                "Red light \u{2013} fault \u{2013} green light \u{2013} ready",
                "Green light \u{2013} fault",
                "Green light \u{2013} ready",
            ),
            (
                "Red light - fault - green light - ready",
                "Green light - fault",
                "Red light - fault",
            ),
            // Consecutive meaning clauses stand in adjacent page
            // clauses.
            (
                "Red light \u{2013} fault \u{2013} green light \u{2013} ready",
                "Red light \u{2013} ready",
                "Red light \u{2013} fault",
            ),
            (
                "Red light - fault - green light - ready",
                "Red light - ready",
                "Fault - green light",
            ),
            (
                "Red light: fault, green light: ready.",
                "Red light: ready",
                "Green light: ready",
            ),
            // Contractions without an apostrophe are negations.
            (
                "Dont open the door, open the lid.",
                "Dont open the lid",
                "Dont open the door",
            ),
            (
                "Do not open the door.",
                "Open the door",
                "Dont open the door",
            ),
            (
                "Do not pull the cable \u{2013} pull the plug.",
                "Do not pull the plug",
                "Pull the plug",
            ),
            (
                "Do not pull the cable and pull the plug.",
                "Do not pull the plug",
                "Do not pull the cable",
            ),
            (
                "Do not use hot water \u{2013} use cold water.",
                "Do not use cold water",
                "Do not use hot water",
            ),
            (
                "Ne pas tirer le câble \u{2013} tirer la fiche.",
                "Ne pas tirer la fiche",
                "Tirer la fiche",
            ),
            (
                "Entrée d'eau chaude \u{2013} sortie d'eau froide.",
                "Entrée d'eau froide",
                "Entrée d'eau chaude",
            ),
            (
                "Non tirare il cavo \u{2013} tirare la spina.",
                "Non tirare la spina",
                "Tirare la spina",
            ),
            (
                "Non usare acqua calda - usare acqua fredda.",
                "Non usare acqua fredda",
                "Non usare acqua calda",
            ),
            (
                "Niet aan de kabel trekken \u{2013} aan de stekker trekken.",
                "Niet aan de stekker trekken",
                "Aan de stekker trekken",
            ),
            (
                "Nicht am Kabel ziehen \u{2013} am Stecker ziehen.",
                "Nicht am Stecker ziehen",
                "Nicht am Kabel ziehen",
            ),
        ];
        for (page, bad, ok) in cases {
            let g = Grounder::new(page);
            assert!(!g.uses_page_words(bad), "{page} / {bad}");
            assert!(g.uses_page_words(ok), "{page} / {ok}");
        }
    }

    /// A negation in another clause does not count against a
    /// meaning, and negations of one kind are the same.
    #[test]
    fn negations_in_other_clauses_and_of_one_kind() {
        let ok: &[(&str, &str)] = &[
            ("Cannot start: door open.", "Door open"),
            ("No water: check the tap.", "Check the tap"),
            ("Pas de sel : remplir le réservoir.", "Remplir le réservoir"),
            ("Kein Wasser: Wasserhahn prüfen.", "Wasserhahn prüfen"),
            ("Geen water; kraan controleren.", "Kraan controleren"),
            ("Never open the door.", "Do not open the door"),
            ("Never open the door.", "Don't open the door"),
            ("Do not open the door.", "Never open the door"),
            ("Tür nie öffnen.", "Tür nicht öffnen"),
            ("Ne jamais ouvrir la porte.", "Ne pas ouvrir la porte"),
            ("Mai aprire lo sportello.", "Non aprire lo sportello"),
            ("Non aprire mai lo sportello.", "Non aprire lo sportello"),
            ("Deur nooit openen.", "Deur niet openen"),
        ];
        for (page, meaning) in ok {
            assert!(
                Grounder::new(page).uses_page_words(meaning),
                "{page} / {meaning}"
            );
        }
        let bad: &[(&str, &str)] = &[
            ("Cannot start: door open.", "Door cannot open"),
            ("Never open the door.", "Open the door"),
            ("Tür nie öffnen.", "Tür öffnen"),
            ("Deur nooit openen.", "Deur openen"),
            ("No water: check the tap.", "No tap"),
        ];
        for (page, meaning) in bad {
            assert!(
                !Grounder::new(page).uses_page_words(meaning),
                "{page} / {meaning}"
            );
        }
    }

    /// P3-5r5/2–3: a German or Dutch `nicht`/`niet` negates its whole
    /// clause, wherever it stands; the page's own wording still matches.
    #[test]
    fn clause_negations_negate_the_whole_clause() {
        let bad: &[(&str, &str)] = &[
            (
                "Öffnen Sie die Tür nicht während des Programms.",
                "Öffnen Sie die Tür",
            ),
            (
                "Berühren Sie das Gerät nicht mit nassen Händen.",
                "Berühren Sie das Gerät",
            ),
            ("Open de deur niet tijdens het programma.", "Open de deur"),
            ("Öffnen Sie die Tür nicht.", "Öffnen Sie die Tür"),
            ("Tür nicht öffnen.", "Tür öffnen"),
            (
                "Raak het apparaat nooit aan met natte handen.",
                "Raak het apparaat aan",
            ),
            (
                "Stellen Sie die heiße Pfanne nicht auf die kalte Platte.",
                "Stellen Sie die kalte Pfanne nicht auf die heiße Platte",
            ),
        ];
        for (page, meaning) in bad {
            assert!(
                !Grounder::new(page).uses_page_words(meaning),
                "{page} / {meaning}"
            );
        }
        let ok: &[(&str, &str)] = &[
            (
                "Öffnen Sie die Tür nicht während des Programms.",
                "Öffnen Sie die Tür nicht",
            ),
            (
                "Öffnen Sie die Tür nicht während des Programms.",
                "Tür nicht öffnen",
            ),
            ("Öffnen Sie die Tür nicht.", "Tür nicht öffnen"),
            ("Öffnen Sie die Tür nicht.", "Öffnen Sie die Tür nicht"),
            ("Tür nicht öffnen.", "Tür nicht öffnen"),
            (
                "Open de deur niet tijdens het programma.",
                "Open de deur niet",
            ),
            (
                "Deur niet openen tijdens het programma.",
                "Niet openen deur",
            ),
            (
                "Do not use, under any circumstances, hot water.",
                "Do not use hot water",
            ),
            (
                "Stellen Sie die heiße Pfanne nicht auf die kalte Platte.",
                "Stellen Sie die heiße Pfanne nicht auf die kalte Platte",
            ),
        ];
        for (page, meaning) in ok {
            assert!(
                Grounder::new(page).uses_page_words(meaning),
                "{page} / {meaning}"
            );
        }
    }

    /// A short word before a quantity is a code after an error
    /// word, and one or two capitals are a code with no word before them.
    #[test]
    fn short_codes_before_a_quantity_after_error_words() {
        let g = Grounder::new("Wait 24 min. Heat to 24 °C. Spin at 24 rpm. Dry for 24 h.");
        for bad in [
            "Code F\u{2014}24 min.",
            "Fault F (24 min).",
            "Error F (24 °C).",
            "F (24 °C) means a fault.",
            "UL (24 rpm) means a fault.",
            "AB\u{2014}24 h means a fault.",
            "Mode: F (24 °C).",
        ] {
            assert!(!g.grounded(bad), "{bad}");
        }
        let g = Grounder::new("Wash at 40 °C. Assemble the 5 parts. Wait 24 min.");
        for ok in [
            "Programme A (40 °C).",
            "Section A (5 parts).",
            "Wait 24 min.",
            "In\u{2014}24 min.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
    }

    /// A long OCR line is checked in about linear time.
    #[test]
    fn long_lines_are_checked_fast() {
        let words = ["water", "pressure", "door", "filter", "drum", "not", "the"];
        let line: Vec<&str> = (0..5000).map(|i| words[i * 7 % 11 % words.len()]).collect();
        let page = format!("{} child lock active", line.join(" "));
        let g = Grounder::new(&page);
        let started = std::time::Instant::now();
        assert!(!g.uses_page_words("Salt container empty"));
        assert!(!g.uses_page_words("Water pressure low"));
        assert!(g.uses_page_words("Child lock active"));
        assert!(!g.uses_page_words("Drum not water filter door pressure low"));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// A label counts as printed only within one clause of one
    /// line, without a page negation it does not carry, and short.
    #[test]
    fn printed_labels_stay_in_their_clause_and_keep_negations() {
        let g = Grounder::new(
            "Do not open. The door is hot.\nNever press START while the drum turns.\n\
             Press START to begin.\nDo not touch the glass.\nOpen the lid, then\nfill the tank.\n\
             Öffnen Sie die Tür nicht während des Programms.\nSuper freeze\n\
             Do not, under any circumstances, open the hatch.",
        );
        // Spliced across a sentence or a line break: not printed.
        assert!(!g.prints_label("open the door"));
        assert!(!g.prints_label("then fill the tank"));
        assert!(!g.prints_label("lid fill"));
        // A negation earlier in its clause, a German clause negation later,
        // or one carried from an earlier clause: not printed.
        assert!(!g.prints_label("press START while the drum turns"));
        assert!(!g.prints_label("touch the glass"));
        assert!(!g.prints_label("Öffnen Sie die Tür"));
        assert!(!g.prints_label("open the hatch"));
        // As written, with its own negation, or a plain label: printed.
        assert!(g.prints_label("Press START"));
        assert!(g.prints_label("PRESS start to begin"));
        assert!(g.prints_label("Do not touch"));
        assert!(g.prints_label("Don't touch the glass"));
        assert!(g.prints_label("Never press START"));
        assert!(g.prints_label("Super freeze"));
        assert!(g.prints_label("The door is hot"));
        // A label of two clauses, or over six words, is not.
        assert!(!g.prints_label("Do not open. The door"));
        assert!(!g.prints_label("Never press START while the drum turns"));
        assert!(!g.prints_label(""));
        // The plain phrase test still folds punctuation (grounding only).
        assert!(g.has_phrase("open the door"));
        // A label cut where the page is cut: printed (never across a
        // sentence or a negation).
        let g = Grounder::new("Fig. 3: turn the filter anticlockwise.\nDo not, ever, touch.");
        assert!(g.prints_label("Fig. 3"));
        assert!(g.prints_label("Fig. 3: turn the filter"));
        assert!(!g.prints_label("Fig 3"));
        assert!(g.prints_label("3: turn"));
        assert!(!g.prints_label("ever, touch"));
        assert!(g.prints_label("Do not, ever, touch"));
    }

    /// A one- or two-letter word before a quantity with its unit
    /// is prose, not a code prefix.
    #[test]
    fn short_words_before_a_quantity_are_not_codes() {
        let g = Grounder::new("Wash at 40 °C. Assemble the 5 parts. Wait 2 hours. Fill to 50 %.");
        for ok in [
            "Programme A (40 °C).",
            "Programme A (40°C).",
            "Section A (5 parts).",
            "In—2 hours.",
            "At—40 °C.",
            "Level B: 50 %.",
            "Mode A = 40 °C.",
            "Step B – 2 hours.",
        ] {
            assert!(g.grounded(ok), "{ok}");
        }
        for bad in ["A (24)", "F—24", "F (40)", "AB—2", "F = 5"] {
            assert!(!g.grounded(&format!("{bad} means a fault.")), "{bad}");
        }
    }
}
