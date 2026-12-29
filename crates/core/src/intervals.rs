//! Maintenance intervals: rule-based extraction of "every 6 months",
//! "alle 3 Monate", "tous les mois" … from page text, and calendar
//! arithmetic for recurring tasks.
//!
//! Extraction works per sentence. A sentence with a calendar interval
//! ("every 3 months", "monthly", "einmal im Jahr", "chaque semaine") becomes
//! one [`FoundInterval`]; usage-based intervals ("after 30 cycles", "nach
//! 500 Betriebsstunden", "après 50 utilisations") are noted as non-calendar
//! (`usage`), since a calendar cannot schedule them. The quote is always an
//! exact substring of the page text, so the UI can show it as the source and
//! a test can find it on the page. No AI, no network.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

/// The unit of a calendar interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Day,
    Week,
    Month,
    Year,
}

impl Unit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Unit::Day => "day",
            Unit::Week => "week",
            Unit::Month => "month",
            Unit::Year => "year",
        }
    }

    pub fn parse(s: &str) -> Option<Unit> {
        match s {
            "day" => Some(Unit::Day),
            "week" => Some(Unit::Week),
            "month" => Some(Unit::Month),
            "year" => Some(Unit::Year),
            _ => None,
        }
    }

    /// Largest `every` accepted for this unit (ten years).
    pub const fn max_every(self) -> u32 {
        match self {
            Unit::Day => 3650,
            Unit::Week => 520,
            Unit::Month => 120,
            Unit::Year => 10,
        }
    }
}

/// "Every `every` `unit`s".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Interval {
    pub every: u32,
    pub unit: Unit,
}

impl Interval {
    pub const fn new(every: u32, unit: Unit) -> Self {
        Interval { every, unit }
    }

    /// Whether `every` is between 1 and the unit's maximum.
    pub fn is_valid(self) -> bool {
        (1..=self.unit.max_every()).contains(&self.every)
    }
}

/// A maintenance interval found in page text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FoundInterval {
    /// The source sentence, exactly as on the page (trimmed).
    pub quote: String,
    /// A task title proposed from the sentence (the interval phrase removed).
    pub title: String,
    /// The calendar interval, if the sentence has one.
    pub interval: Option<Interval>,
    /// A usage-based interval as written ("after 30 cycles"): not schedulable
    /// by the calendar, shown as a note.
    pub usage: Option<String>,
}

/// Version of the extraction rules (bump when results change).
pub const INTERVAL_RULES_VERSION: u32 = 1;

/// Longest sentence considered (longer runs are tables or garbage).
const MAX_SENTENCE_CHARS: usize = 400;
/// Longest proposed title (characters).
pub const MAX_TITLE_CHARS: usize = 80;

const NUM_EN: &str =
    r"\d{1,3}|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|eighteen|twenty-four";
const NUM_DE: &str = r"\d{1,3}|eine[mn]?|ein|zwei|drei|vier|fünf|sechs|sieben|acht|neun|zehn|elf|zwölf|achtzehn|vierundzwanzig";
const NUM_FR: &str = r"\d{1,3}|une|un|deux|trois|quatre|cinq|six|sept|huit|neuf|dix|onze|douze|dix-huit|vingt-quatre";

fn number(word: &str) -> Option<u32> {
    let w = word.to_lowercase();
    if let Ok(n) = w.parse::<u32>() {
        return Some(n);
    }
    Some(match w.as_str() {
        "one" | "ein" | "eine" | "einen" | "einem" | "un" | "une" | "a" | "an" => 1,
        "two" | "zwei" | "deux" => 2,
        "three" | "drei" | "trois" => 3,
        "four" | "vier" | "quatre" => 4,
        "five" | "fünf" | "cinq" => 5,
        "six" | "sechs" => 6,
        "seven" | "sieben" | "sept" => 7,
        "eight" | "acht" | "huit" => 8,
        "nine" | "neun" | "neuf" => 9,
        "ten" | "zehn" | "dix" => 10,
        "eleven" | "elf" | "onze" => 11,
        "twelve" | "zwölf" | "douze" => 12,
        "eighteen" | "achtzehn" | "dix-huit" => 18,
        "twenty-four" | "vierundzwanzig" | "vingt-quatre" => 24,
        _ => return None,
    })
}

/// A unit word in any of the three languages.
fn unit_word(word: &str) -> Option<Unit> {
    let w = word.to_lowercase();
    let w = w.as_str();
    if w.starts_with("day")
        || w.starts_with("tag")
        || w.starts_with("jour")
        || w == "täglich"
        || w == "daily"
    {
        Some(Unit::Day)
    } else if w.starts_with("week") || w.starts_with("woche") || w.starts_with("semaine") {
        Some(Unit::Week)
    } else if w.starts_with("month") || w.starts_with("monat") || w == "mois" {
        Some(Unit::Month)
    } else if w.starts_with("year")
        || w.starts_with("jahr")
        || w == "an"
        || w == "ans"
        || w.starts_with("année")
    {
        Some(Unit::Year)
    } else {
        None
    }
}

/// How a rule's captures become an interval.
enum Rule {
    /// Group `n` (optional; 1 when absent) and group `unit`.
    CountUnit(Regex),
    /// Group `unit`; the count is fixed.
    Fixed(Regex, u32),
    /// Group `times` ("once"/"twice"…) per group `unit`.
    TimesPer(Regex),
    /// A whole word with a known interval ("monthly", "vierteljährlich").
    Word(Regex),
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("bad interval regex {pattern}: {e}"))
}

static CALENDAR: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // English
        Rule::CountUnit(re(&format!(
            r"(?i)\b(?:every|each)\s+(?:(?P<n>{NUM_EN})\s*(?:(?:-|–|to|or)\s*(?:{NUM_EN})\s+)?)?(?P<unit>days?|weeks?|months?|years?)\b"
        ))),
        Rule::Fixed(
            re(r"(?i)\bevery\s+other\s+(?P<unit>day|week|month|year)\b"),
            2,
        ),
        Rule::TimesPer(re(
            r"(?i)\b(?P<times>once|one\s+time|twice|two\s+times)\s+(?:a|an|per|every|each)\s+(?P<unit>day|week|month|year)\b",
        )),
        Rule::Word(re(
            r"(?i)\b(?:daily|weekly|fortnightly|monthly|quarterly|half-yearly|semi-annually|bi-annually|biannually|yearly|annually)\b",
        )),
        // German
        Rule::CountUnit(re(&format!(
            r"(?i)\balle\s+(?P<n>{NUM_DE})\s*(?:(?:-|–|bis|oder)\s*(?:{NUM_DE})\s+)?(?P<unit>Tage?n?|Wochen?|Monate?n?|Jahre?n?)\b"
        ))),
        Rule::Fixed(
            re(r"(?i)\bjede[nrs]?\s+(?P<unit>Tag|Woche|Monat|Jahr)\b"),
            1,
        ),
        Rule::TimesPer(re(
            r"(?i)\b(?P<times>einmal|1\s*-?\s*mal|zweimal|2\s*-?\s*mal)\s+(?:pro|im|in\s+der|je|jede[nrs]?)\s+(?P<unit>Tag|Woche|Monat|Jahr)\b",
        )),
        Rule::Word(re(
            r"(?i)\b(?:täglich|wöchentlich|monatlich|vierteljährlich|halbjährlich|alljährlich|jährlich)\b",
        )),
        // French
        Rule::CountUnit(re(&format!(
            r"(?i)\b(?:tous|toutes)\s+les\s+(?:(?P<n>{NUM_FR})\s*(?:(?:-|–|à|ou)\s*(?:{NUM_FR})\s+)?)?(?P<unit>jours|semaines|mois|ans|années)\b"
        ))),
        Rule::Fixed(
            re(r"(?i)\bchaque\s+(?P<unit>jour|semaine|mois|année|an)\b"),
            1,
        ),
        Rule::TimesPer(re(
            r"(?i)\b(?P<times>une\s+fois|1\s+fois|deux\s+fois|2\s+fois)\s+par\s+(?P<unit>jour|semaine|mois|année|an)\b",
        )),
        Rule::Word(re(
            r"(?i)\b(?:quotidiennement|hebdomadairement|mensuellement|trimestriellement|semestriellement|annuellement)\b",
        )),
    ]
});

/// Usage-based intervals: "after 30 cycles", "alle 500 Betriebsstunden",
/// "toutes les 50 utilisations".
static USAGE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(
            r"(?i)\b(?:after|every)\s+(?:(?:approx(?:imately|\.)?|about|around|roughly)\s+)?\d[\d,.]*\s+(?:wash(?:ing)?\s+cycles|cycles?|uses|washes|brews|cups|loads|programmes|programs|operating\s+hours|hours\s+of\s+(?:use|operation)|hours|kilometres|kilometers|km|miles)\b",
        ),
        re(
            r"(?i)\b(?:nach|alle)\s+(?:(?:ca\.|etwa|rund)\s+)?\d[\d.]*\s+(?:Spülgängen|Spülgänge|Waschgängen|Waschgänge|Zyklen|Betriebsstunden|Stunden|Anwendungen|Bezügen|Tassen|Brühvorgängen|Programmen|Kilometern|Kilometer|km)\b",
        ),
        re(
            r"(?i)\b(?:après|toutes\s+les|tous\s+les)\s+(?:(?:environ)\s+)?\d[\d.\u{a0} ]*\s+(?:cycles|utilisations|lavages|heures|tasses|programmes|kilomètres|km)\b",
        ),
    ]
});

/// Sentences about the warranty are not maintenance.
static WARRANTY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)warrant|guarantee|garantie|gewährleistung"));

fn word_interval(word: &str) -> Option<Interval> {
    let w = word.to_lowercase();
    Some(match w.as_str() {
        "daily" | "täglich" | "quotidiennement" => Interval::new(1, Unit::Day),
        "weekly" | "wöchentlich" | "hebdomadairement" => Interval::new(1, Unit::Week),
        "fortnightly" => Interval::new(2, Unit::Week),
        "monthly" | "monatlich" | "mensuellement" => Interval::new(1, Unit::Month),
        "quarterly" | "vierteljährlich" | "trimestriellement" => Interval::new(3, Unit::Month),
        "half-yearly" | "semi-annually" | "bi-annually" | "biannually" | "halbjährlich"
        | "semestriellement" => Interval::new(6, Unit::Month),
        "yearly" | "annually" | "jährlich" | "alljährlich" | "annuellement" => {
            Interval::new(1, Unit::Year)
        }
        _ => return None,
    })
}

/// "twice a year" → every 6 months; "twice a month" → every 2 weeks.
fn times_per(times: &str, unit: Unit) -> Option<Interval> {
    let t = times.to_lowercase();
    let twice = t.starts_with("twice")
        || t.starts_with("two")
        || t.starts_with("zwei")
        || t.starts_with('2')
        || t.starts_with("deux");
    if !twice {
        return Some(Interval::new(1, unit));
    }
    match unit {
        Unit::Year => Some(Interval::new(6, Unit::Month)),
        Unit::Month => Some(Interval::new(2, Unit::Week)),
        Unit::Week | Unit::Day => None,
    }
}

impl Rule {
    fn regex(&self) -> &Regex {
        match self {
            Rule::CountUnit(r) | Rule::Fixed(r, _) | Rule::TimesPer(r) | Rule::Word(r) => r,
        }
    }

    fn interval(&self, c: &Captures<'_>) -> Option<Interval> {
        let unit = || unit_word(c.name("unit")?.as_str());
        match self {
            Rule::CountUnit(_) => {
                let n = match c.name("n") {
                    Some(m) => number(m.as_str())?,
                    None => 1,
                };
                Some(Interval::new(n, unit()?))
            }
            Rule::Fixed(_, n) => Some(Interval::new(*n, unit()?)),
            Rule::TimesPer(_) => times_per(c.name("times")?.as_str(), unit()?),
            Rule::Word(_) => word_interval(c.get(0)?.as_str()),
        }
    }
}

/// The first calendar interval in `s`, with the matched byte range.
fn calendar(s: &str) -> Option<(Interval, std::ops::Range<usize>)> {
    let mut best: Option<(Interval, std::ops::Range<usize>)> = None;
    for rule in CALENDAR.iter() {
        for c in rule.regex().captures_iter(s) {
            let Some(m) = c.get(0) else { continue };
            if let Some(iv) = rule.interval(&c).filter(|iv| iv.is_valid())
                && best.as_ref().is_none_or(|(_, r)| m.start() < r.start)
            {
                best = Some((iv, m.range()));
            }
        }
    }
    best
}

/// Every calendar interval phrase in `s` (byte ranges, any order): all of
/// them are cut out of a title, not only the first.
fn calendar_phrases(s: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    for rule in CALENDAR.iter() {
        for c in rule.regex().captures_iter(s) {
            let Some(m) = c.get(0) else { continue };
            if rule.interval(&c).is_some_and(|iv| iv.is_valid()) {
                out.push(m.range());
            }
        }
    }
    out
}

fn usage(s: &str) -> Option<std::ops::Range<usize>> {
    USAGE
        .iter()
        .filter_map(|r| r.find(s).map(|m| m.range()))
        .min_by_key(|r| r.start)
}

/// Words that may not stay next to the place an interval phrase was cut
/// out of a title.
const DANGLING: &[&str] = &[
    "or",
    "and",
    "at least",
    "approximately",
    "about",
    "at",
    "oder",
    "und",
    "mindestens",
    "etwa",
    "ca.",
    "ou",
    "et",
    "au moins",
    "environ",
];

fn tidy(s: &str) -> String {
    let t = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" ,", ",")
        .replace(" ;", ";")
        .replace(" .", ".");
    t.trim_matches(is_edge).to_owned()
}

/// Characters trimmed from the edges of a title.
fn is_edge(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            ',' | ';' | ':' | '-' | '–' | '—' | '.' | '!' | '(' | ')' | '•' | '*'
        )
}

/// `s` without dangling words ("or", "at least", ...) at its start, as left
/// over right after a cut-out interval phrase. Char-safe: the words are
/// ASCII and compared with `get`, which never splits a character.
fn strip_leading_dangling(s: &str) -> &str {
    let mut t = s;
    loop {
        let trimmed = t.trim_start_matches(is_edge);
        let hit = DANGLING.iter().find_map(|w| {
            let head = trimmed.get(..w.len())?;
            let rest = &trimmed[w.len()..];
            (head.eq_ignore_ascii_case(w)
                && rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
            .then_some(rest)
        });
        match hit {
            Some(rest) => t = rest,
            None => return t,
        }
    }
}

/// `s` without dangling words at its end, as left over right before a
/// cut-out interval phrase.
fn strip_trailing_dangling(s: &str) -> &str {
    let mut t = s;
    loop {
        let trimmed = t.trim_end_matches(char::is_whitespace);
        let hit = DANGLING.iter().find_map(|w| {
            let at = trimmed.len().checked_sub(w.len())?;
            let tail = trimmed.get(at..)?;
            let rest = &trimmed[..at];
            (tail.eq_ignore_ascii_case(w)
                && rest
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric()))
            .then_some(rest)
        });
        match hit {
            Some(rest) => t = rest,
            None => return t,
        }
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// At most `max` characters, cut at a word boundary with "…".
pub fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max - 1).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > max / 2 => &cut[..i],
        _ => cut.as_str(),
    };
    format!("{}…", cut.trim_end())
}

/// A title from the sentence without the interval phrases.
fn title(sentence: &str, cut: &[std::ops::Range<usize>]) -> String {
    let mut sorted = cut.to_vec();
    sorted.sort_by_key(|r| r.start);
    // Overlapping phrases (two rules matching the same words) are cut once.
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for r in sorted {
        match ranges.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => ranges.push(r),
        }
    }
    let mut rest = String::new();
    let mut at = 0;
    let mut after_cut = false;
    for r in ranges {
        if r.start >= at {
            let mut piece = &sentence[at..r.start];
            if after_cut {
                piece = strip_leading_dangling(piece);
            }
            rest.push_str(strip_trailing_dangling(piece));
            rest.push(' ');
            at = r.end;
            after_cut = true;
        }
    }
    let mut piece = &sentence[at..];
    if after_cut {
        piece = strip_leading_dangling(piece);
    }
    rest.push_str(piece);
    let t = tidy(&rest);
    let t = if t.chars().count() < 3 {
        tidy(sentence)
    } else {
        t
    };
    shorten(&capitalise(&t), MAX_TITLE_CHARS)
}

/// Abbreviations whose period does not end a sentence.
const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "approx", "ca", "z.b", "z. b", "bzw", "ggf", "usw", "etc", "fig", "abb", "s",
    "p", "no", "nr", "env", "cf", "min", "max", "vgl",
];

/// Splits `text` into sentences: byte ranges, trimmed. A sentence ends at
/// `.`, `!` or `?` followed by whitespace, at a blank line, or at a line
/// break followed by a line that starts like a new item (capital letter,
/// digit or bullet) when the line before does not continue (comma, hyphen).
pub fn sentences(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    let push = |out: &mut Vec<std::ops::Range<usize>>, s: usize, e: usize| {
        let slice = &text[s..e];
        let lead = slice.len() - slice.trim_start().len();
        let trail = slice.len() - slice.trim_end().len();
        if lead + trail < slice.len() {
            out.push(s + lead..e - trail);
        }
    };
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        let end_here = match b {
            b'.' | b'!' | b'?' => {
                next.is_none_or(|n| n.is_ascii_whitespace())
                    && !(b == b'.' && abbreviation(&text[start..i]))
            }
            b'\n' => {
                let line_before = text[start..i].trim_end();
                let rest = &text[i + 1..];
                let next_line = rest.trim_start_matches([' ', '\t', '\r']);
                next_line.starts_with('\n')
                    || (!line_before.ends_with([',', '-', '(', '/'])
                        && next_line.chars().next().is_some_and(|c| {
                            c.is_uppercase() || c.is_ascii_digit() || "•-*–·▪".contains(c)
                        }))
            }
            _ => false,
        };
        if end_here {
            let e = if b == b'\n' { i } else { i + 1 };
            push(&mut out, start, e);
            start = i + 1;
        }
        i += 1;
    }
    push(&mut out, start, text.len());
    out
}

fn abbreviation(before: &str) -> bool {
    let word = before
        .rsplit(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .to_lowercase();
    // A single letter or digit before the period ("Fig. 3", "1. Step") or
    // a known abbreviation.
    word.chars().count() == 1 || ABBREVIATIONS.contains(&word.as_str())
}

/// Maintenance intervals in a page's text, in page order, one per
/// sentence (the first calendar interval wins; a usage-based one is kept as
/// a note). Sentences without an interval give nothing.
pub fn extract_intervals(text: &str) -> Vec<FoundInterval> {
    let mut out: Vec<FoundInterval> = Vec::new();
    for r in sentences(text) {
        let s = &text[r];
        if s.chars().count() > MAX_SENTENCE_CHARS || WARRANTY.is_match(s) {
            continue;
        }
        let cal = calendar(s);
        let use_range = usage(s);
        if cal.is_none() && use_range.is_none() {
            continue;
        }
        // The first calendar phrase gives the interval; every one of them
        // is cut from the title ("every month, or every year").
        let mut cut = if cal.is_some() {
            calendar_phrases(s)
        } else {
            Vec::new()
        };
        if let Some(r) = &use_range {
            cut.push(r.clone());
        }
        let found = FoundInterval {
            quote: s.to_owned(),
            title: title(s, &cut),
            interval: cal.map(|(iv, _)| iv),
            usage: use_range.map(|r| s[r].split_whitespace().collect::<Vec<_>>().join(" ")),
        };
        if !out.iter().any(|f| f.quote == found.quote) {
            out.push(found);
        }
    }
    out
}

// ------------------------------------------------------------- calendar --

/// Days in `month` (1..=12) of `year`.
pub fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Parses `YYYY-MM-DD` (a real calendar date).
pub fn parse_date(s: &str) -> Option<(i64, u32, u32)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    ((1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m) && y >= 1).then_some((y, m, d))
}

fn format_date(y: i64, m: u32, d: u32) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 (H. Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date (year, month, day) of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Whole days from `a` to `b` (negative when `b` is earlier).
pub fn days_between(a: &str, b: &str) -> Option<i64> {
    let (ya, ma, da) = parse_date(a)?;
    let (yb, mb, db) = parse_date(b)?;
    Some(days_from_civil(yb, mb, db) - days_from_civil(ya, ma, da))
}

/// `date` plus `days` days.
pub fn add_days(date: &str, days: i64) -> Option<String> {
    let (y, m, d) = parse_date(date)?;
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) + days);
    (1..=9999).contains(&y).then(|| format_date(y, m, d))
}

/// `date` plus one interval. Months and years keep the day of the month,
/// clamped to the month's length: Jan 31 + 1 month = Feb 28 (29 in a leap
/// year); Feb 29 + 1 year = Feb 28.
pub fn add_interval(date: &str, iv: Interval) -> Option<String> {
    let (y, m, d) = parse_date(date)?;
    let n = i64::from(iv.every);
    match iv.unit {
        Unit::Day => add_days(date, n),
        Unit::Week => add_days(date, n * 7),
        Unit::Month | Unit::Year => {
            let months = if iv.unit == Unit::Year { n * 12 } else { n };
            let total = y * 12 + i64::from(m - 1) + months;
            let (ny, nm) = (
                total.div_euclid(12),
                u32::try_from(total.rem_euclid(12)).ok()? + 1,
            );
            let nd = d.min(days_in_month(ny, nm));
            (1..=9999).contains(&ny).then(|| format_date(ny, nm, nd))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> FoundInterval {
        let found = extract_intervals(text);
        assert_eq!(found.len(), 1, "{text:?} → {found:?}");
        found.into_iter().next().unwrap()
    }

    fn iv(every: u32, unit: Unit) -> Option<Interval> {
        Some(Interval::new(every, unit))
    }

    #[test]
    fn english_sentences() {
        let cases = [
            ("Descale every 3 months.", iv(3, Unit::Month), "Descale"),
            (
                "Clean the filter every two weeks to keep the pump free.",
                iv(2, Unit::Week),
                "Clean the filter to keep the pump free",
            ),
            (
                "Replace the water filter every 6 months",
                iv(6, Unit::Month),
                "Replace the water filter",
            ),
            (
                "Check the door seal monthly.",
                iv(1, Unit::Month),
                "Check the door seal",
            ),
            (
                "Have the boiler serviced once a year.",
                iv(1, Unit::Year),
                "Have the boiler serviced",
            ),
            (
                "Test the alarm every week.",
                iv(1, Unit::Week),
                "Test the alarm",
            ),
            (
                "Clean the lint filter every other day.",
                iv(2, Unit::Day),
                "Clean the lint filter",
            ),
            (
                "Inspect the hoses twice a year.",
                iv(6, Unit::Month),
                "Inspect the hoses",
            ),
            (
                "Descale the machine every 3-6 months.",
                iv(3, Unit::Month),
                "Descale the machine",
            ),
        ];
        for (text, interval, title) in cases {
            let f = one(text);
            assert_eq!(f.interval, interval, "{text}");
            assert_eq!(f.title, title, "{text}");
            assert_eq!(f.quote, text.trim());
            assert!(text.contains(&f.quote));
        }
    }

    #[test]
    fn german_sentences() {
        let cases = [
            (
                "Entkalken Sie das Gerät alle 3 Monate.",
                iv(3, Unit::Month),
                "Entkalken Sie das Gerät",
            ),
            (
                "Den Filter alle zwei Wochen reinigen.",
                iv(2, Unit::Week),
                "Den Filter reinigen",
            ),
            (
                "Die Türdichtung monatlich prüfen.",
                iv(1, Unit::Month),
                "Die Türdichtung prüfen",
            ),
            (
                "Lassen Sie die Heizung einmal im Jahr warten.",
                iv(1, Unit::Year),
                "Lassen Sie die Heizung warten",
            ),
            (
                "Rauchmelder jeden Monat testen.",
                iv(1, Unit::Month),
                "Rauchmelder testen",
            ),
            (
                "Das Sieb vierteljährlich reinigen.",
                iv(3, Unit::Month),
                "Das Sieb reinigen",
            ),
            (
                "Wassertank alle 6 Monate wechseln.",
                iv(6, Unit::Month),
                "Wassertank wechseln",
            ),
        ];
        for (text, interval, title) in cases {
            let f = one(text);
            assert_eq!(f.interval, interval, "{text}");
            assert_eq!(f.title, title, "{text}");
            assert!(text.contains(&f.quote));
        }
    }

    #[test]
    fn french_sentences() {
        let cases = [
            (
                "Détartrez la machine tous les mois.",
                iv(1, Unit::Month),
                "Détartrez la machine",
            ),
            (
                "Nettoyez le filtre tous les 3 mois.",
                iv(3, Unit::Month),
                "Nettoyez le filtre",
            ),
            (
                "Remplacez la cartouche toutes les deux semaines.",
                iv(2, Unit::Week),
                "Remplacez la cartouche",
            ),
            (
                "Faites entretenir la chaudière une fois par an.",
                iv(1, Unit::Year),
                "Faites entretenir la chaudière",
            ),
            (
                "Testez le détecteur chaque semaine.",
                iv(1, Unit::Week),
                "Testez le détecteur",
            ),
            (
                "Vérifiez le joint mensuellement.",
                iv(1, Unit::Month),
                "Vérifiez le joint",
            ),
            (
                "Nettoyez le bac tous les ans.",
                iv(1, Unit::Year),
                "Nettoyez le bac",
            ),
        ];
        for (text, interval, title) in cases {
            let f = one(text);
            assert_eq!(f.interval, interval, "{text}");
            assert_eq!(f.title, title, "{text}");
            assert!(text.contains(&f.quote));
        }
    }

    #[test]
    fn usage_intervals_are_not_calendar() {
        let f = one("Clean the brewing unit after 30 cycles.");
        assert_eq!(f.interval, None);
        assert_eq!(f.usage.as_deref(), Some("after 30 cycles"));
        assert_eq!(f.title, "Clean the brewing unit");
        let f = one("Den Filter nach 500 Betriebsstunden ersetzen.");
        assert_eq!(f.interval, None);
        assert_eq!(f.usage.as_deref(), Some("nach 500 Betriebsstunden"));
        let f = one("Nettoyez le groupe après 50 utilisations.");
        assert_eq!(f.usage.as_deref(), Some("après 50 utilisations"));
        // Both: the calendar interval schedules, the usage one is a note.
        let f = one("Descale every 3 months or after 200 cups.");
        assert_eq!(f.interval, iv(3, Unit::Month));
        assert_eq!(f.usage.as_deref(), Some("after 200 cups"));
        assert_eq!(f.title, "Descale");
    }

    #[test]
    fn sentences_without_an_interval_give_nothing() {
        for text in [
            "Press E to start.",
            "The machine weighs 45 kg and has 3 programs.",
            "Drücken Sie die Taste 3 Sekunden lang.",
            "Appuyez sur le bouton pendant 3 secondes.",
            "Every machine is tested before delivery in 2 factories.",
            "The warranty is valid for two years; register it every year.",
            "",
            "Page 12",
        ] {
            assert!(extract_intervals(text).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_page_gives_one_suggestion_per_sentence_with_exact_quotes() {
        let page = "Care and maintenance\n\nDescale the appliance every 3 months. \
                    Use only the supplied descaler.\nClean the filter monthly\nCheck the hoses\n\
                    for cracks every year, e.g. before winter.\n";
        let found = extract_intervals(page);
        assert_eq!(found.len(), 3, "{found:#?}");
        assert_eq!(found[0].quote, "Descale the appliance every 3 months.");
        assert_eq!(found[1].quote, "Clean the filter monthly");
        assert_eq!(found[1].interval, iv(1, Unit::Month));
        // A sentence wrapped across lines stays one sentence (verbatim).
        assert_eq!(
            found[2].quote,
            "Check the hoses\nfor cracks every year, e.g. before winter."
        );
        assert_eq!(
            found[2].title,
            "Check the hoses for cracks, e.g. before winter"
        );
        for f in &found {
            assert!(page.contains(&f.quote));
        }
    }

    #[test]
    fn every_calendar_phrase_is_cut_from_the_title() {
        // Only the first phrase used to be cut
        // ("Check every year"). The first one still gives the interval.
        let f = one("Check every month, or every year.");
        assert_eq!(f.interval, iv(1, Unit::Month));
        assert_eq!(f.title, "Check");
        let f = one("Rinse the filter weekly, or monthly at least.");
        assert_eq!(f.interval, iv(1, Unit::Week));
        assert_eq!(f.title, "Rinse the filter");
        let f = one("Den Filter monatlich oder jährlich reinigen.");
        assert_eq!(f.interval, iv(1, Unit::Month));
        assert_eq!(f.title, "Den Filter reinigen");
        let f = one("Nettoyez le filtre tous les mois ou tous les ans.");
        assert_eq!(f.title, "Nettoyez le filtre");
    }

    #[test]
    fn dangling_words_next_to_multibyte_text_do_not_panic() {
        // These once panicked ("not a char boundary") or lost
        // words that were not next to the cut-out interval phrase.
        let f = one("At least 5 °C ambient; clean the condenser every year.");
        assert_eq!(f.interval, iv(1, Unit::Year));
        assert_eq!(f.title, "At least 5 °C ambient; clean the condenser");
        let f = one("At least 1€ every month.");
        assert_eq!(f.interval, iv(1, Unit::Month));
        assert_eq!(f.title, "At least 1€");
        let f = one("At least two people should lift it; check the feet every year.");
        assert_eq!(
            f.title,
            "At least two people should lift it; check the feet"
        );
        // Dangling words right next to the cut still go.
        let f = one("At least once a year, check the anode.");
        assert_eq!(f.title, "Check the anode");
        let f = one("Clean the filter at least every month.");
        assert_eq!(f.title, "Clean the filter");
        let f = one("Mindestens einmal im Jahr die Anode prüfen.");
        assert_eq!(f.title, "Die Anode prüfen");
        let f = one("Vérifiez au moins une fois par an.");
        assert_eq!(f.title, "Vérifiez");
    }

    #[test]
    fn extraction_never_panics_on_arbitrary_unicode() {
        // Many generated strings mixing multi-byte characters, dangling
        // words and interval phrases (a small deterministic generator, so
        // failures reproduce).
        const PARTS: &[&str] = &[
            "at least",
            "At least",
            "at",
            "or",
            "and",
            "about",
            "approximately",
            "ca.",
            "mindestens",
            "etwa",
            "oder",
            "und",
            "au moins",
            "environ",
            "ou",
            "et",
            "every year",
            "every 3 months",
            "monthly",
            "alle 2 Wochen",
            "jährlich",
            "tous les mois",
            "une fois par an",
            "after 30 cycles",
            "nach 500 Betriebsstunden",
            "°C",
            "€",
            "ß",
            "İ",
            "ﬁ",
            "é",
            "日本",
            "🙂",
            "\u{301}",
            "–",
            "—",
            "•",
            ".",
            ",",
            ";",
            "!",
            "?",
            "\n",
            "\n\n",
            " ",
            " ",
            " ",
            "5",
            "1€",
            "x",
            "Check",
            "the",
            "filter",
            "(",
            ")",
            "e.g.",
        ];
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20_000 {
            let len = (next() % 14) as usize + 1;
            let mut text = String::new();
            for _ in 0..len {
                text.push_str(PARTS[(next() % PARTS.len() as u64) as usize]);
                if next() % 3 == 0 {
                    text.push(' ');
                }
            }
            for f in extract_intervals(&text) {
                assert!(text.contains(&f.quote), "{text:?}");
                assert!(f.title.chars().count() <= MAX_TITLE_CHARS, "{text:?}");
            }
        }
    }

    #[test]
    fn long_titles_are_shortened() {
        let s = "Remove the cutlery basket, the lower rack and the upper rack and then clean \
                 the filter system carefully under running water every 2 weeks.";
        let f = one(s);
        assert!(f.title.chars().count() <= MAX_TITLE_CHARS, "{}", f.title);
        assert!(f.title.ends_with('…'));
    }

    #[test]
    fn calendar_arithmetic() {
        let m = |n| Interval::new(n, Unit::Month);
        assert_eq!(add_interval("2027-01-31", m(1)).unwrap(), "2027-02-28");
        assert_eq!(add_interval("2028-01-31", m(1)).unwrap(), "2028-02-29");
        assert_eq!(add_interval("2026-12-15", m(3)).unwrap(), "2027-03-15");
        assert_eq!(add_interval("2026-11-30", m(3)).unwrap(), "2027-02-28");
        assert_eq!(add_interval("2026-08-31", m(1)).unwrap(), "2026-09-30");
        assert_eq!(add_interval("2026-03-31", m(12)).unwrap(), "2027-03-31");
        assert_eq!(
            add_interval("2028-02-29", Interval::new(1, Unit::Year)).unwrap(),
            "2029-02-28"
        );
        assert_eq!(
            add_interval("2026-12-25", Interval::new(2, Unit::Week)).unwrap(),
            "2027-01-08"
        );
        assert_eq!(
            add_interval("2026-12-31", Interval::new(1, Unit::Day)).unwrap(),
            "2027-01-01"
        );
        assert_eq!(days_between("2026-12-09", "2027-03-09"), Some(90));
        assert_eq!(days_between("2026-12-09", "2026-12-01"), Some(-8));
        assert_eq!(add_days("2024-02-28", 1).unwrap(), "2024-02-29");
        assert!(parse_date("2026-02-29").is_none());
        assert!(add_interval("nope", m(1)).is_none());
        assert!(!Interval::new(0, Unit::Day).is_valid());
        assert!(!Interval::new(11, Unit::Year).is_valid());
    }
}
