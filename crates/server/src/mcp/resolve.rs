//! The fuzzy device-name resolver behind every MCP tool's `device`
//! argument: "the dishwasher", "dishwasher in the kitchen",
//! "kitchen dishwasher", "Spülmaschine in der Küche", "die Waschmaschine
//! im Keller".
//!
//! A phrase is matched against each device's name, type and category,
//! location (the whole path, "House › Kitchen"), brand and model:
//!
//! * text is folded (lower case; ä/ö/ü → ae/oe/ue, ß → ss, other accents
//!   dropped, format characters removed), so "Küche" and "Kueche" agree;
//! * English and German articles, possessives and prepositions ("the",
//!   "in the", "der", "im", "auf dem") are ignored;
//! * words are stemmed lightly on both sides (plurals and common endings:
//!   "dishwashers", "Waschmaschinen", "Küchen");
//! * a small EN/DE synonym list maps appliance types and rooms to one
//!   concept ("Spülmaschine" = "Geschirrspüler" = "dishwasher", "Keller" =
//!   "basement" = "cellar"), multi-word phrases included ("washing
//!   machine", "living room");
//! * simple German compounds are split when a part is a known type or
//!   room ("Küchenspülmaschine", "Kellerfreezer"), and a model or name
//!   word may be given by its start ("SMV4", "dish").
//!
//! Every word of the phrase must be accounted for by some field; the
//! device whose fields cover it best wins. When the best score is shared,
//! the phrase is ambiguous and the caller gets a short spoken question
//! naming the candidates; nothing matching gives a clear "no device".

use std::collections::HashSet;
use std::sync::LazyLock;

/// A device as the resolver sees it.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub id: i64,
    pub name: String,
    /// The location path ("House › Kitchen").
    pub location: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    /// The device type and category ("Dishwasher", "Kitchen appliances").
    pub kinds: Vec<String>,
}

/// The outcome of resolving a phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// One device (its index in the candidate list).
    One(usize),
    /// Several devices fit equally well (indexes, best first).
    Ambiguous(Vec<usize>),
    /// Nothing fits.
    None,
}

/// Field weights: a word found in the name counts most.
const W_NAME: u32 = 40;
const W_KIND: u32 = 30;
const W_LOCATION: u32 = 25;
const W_BRAND: u32 = 20;
const W_MODEL: u32 = 20;
/// The phrase is the device's name (after folding).
const EXACT: u32 = 1000;

/// Words that never identify a device (EN and DE, already folded).
const STOP: &[&str] = &[
    // English
    "the",
    "a",
    "an",
    "my",
    "our",
    "your",
    "this",
    "that",
    "in",
    "on",
    "at",
    "of",
    "from",
    "by",
    "for",
    "with",
    "to",
    "inside",
    "please",
    "device",
    "appliance",
    "one",
    "s",
    // German
    "der",
    "die",
    "das",
    "den",
    "dem",
    "des",
    "ein",
    "eine",
    "einen",
    "einem",
    "einer",
    "eines",
    "mein",
    "meine",
    "meinen",
    "meinem",
    "meiner",
    "meines",
    "unser",
    "unsere",
    "unseren",
    "unserem",
    "unserer",
    "unseres",
    "dein",
    "deine",
    "im",
    "am",
    "an",
    "auf",
    "bei",
    "beim",
    "vom",
    "von",
    "zum",
    "zur",
    "aus",
    "fuer",
    "mit",
    "bitte",
    "geraet",
    "drin",
    "drinnen",
];

/// Concepts: (canonical name, phrases in English and German). Phrases are
/// folded and stemmed like everything else when the table is built.
const CONCEPTS: &[(&str, &[&str])] = &[
    // Appliance types.
    (
        "dishwasher",
        &[
            "dishwasher",
            "dish washer",
            "dishwashing machine",
            "geschirrspueler",
            "geschirrspuelmaschine",
            "spuelmaschine",
            // Not "Spüler": it stems like "Spüle" (the sink).
        ],
    ),
    (
        "washing_machine",
        &[
            "washing machine",
            "washer",
            "clothes washer",
            "laundry machine",
            "waschmaschine",
            "waschautomat",
            "waschvollautomat",
        ],
    ),
    (
        "dryer",
        &[
            "dryer",
            "tumble dryer",
            "clothes dryer",
            "trockner",
            "waeschetrockner",
            "waeschetrockner",
        ],
    ),
    (
        "fridge",
        &[
            "fridge",
            "refrigerator",
            "fridge freezer",
            "kuehlschrank",
            "kuehl gefrierkombination",
            "kuehlgefrierkombination",
        ],
    ),
    (
        "freezer",
        &[
            "freezer",
            "deep freezer",
            "chest freezer",
            "gefrierschrank",
            "gefriertruhe",
            "tiefkuehltruhe",
            "tiefkuehlschrank",
            "tiefkuehler",
        ],
    ),
    ("oven", &["oven", "backofen", "ofen"]),
    (
        "hob",
        &[
            "hob",
            "stove",
            "cooktop",
            "range",
            "herd",
            "kochfeld",
            "induktionskochfeld",
            "cerankochfeld",
        ],
    ),
    ("microwave", &["microwave", "microwave oven", "mikrowelle"]),
    (
        "coffee_machine",
        &[
            "coffee machine",
            "coffee maker",
            "espresso machine",
            "kaffeemaschine",
            "kaffeevollautomat",
            "espressomaschine",
            "kaffeeautomat",
        ],
    ),
    (
        "hood",
        &[
            "extractor hood",
            "cooker hood",
            "range hood",
            "extractor",
            "dunstabzugshaube",
            "dunstabzug",
            "abzugshaube",
        ],
    ),
    (
        "vacuum",
        &[
            "vacuum",
            "vacuum cleaner",
            "hoover",
            "robot vacuum",
            "staubsauger",
            "saugroboter",
            "staubsaugerroboter",
        ],
    ),
    (
        "heating",
        &[
            "boiler",
            "furnace",
            "heating",
            "heater",
            "heizung",
            "therme",
            "gastherme",
            "heizkessel",
            "heizungsanlage",
        ],
    ),
    ("heat_pump", &["heat pump", "waermepumpe"]),
    (
        "water_heater",
        &[
            "water heater",
            "hot water heater",
            "durchlauferhitzer",
            "warmwasserspeicher",
            "boiler tank",
        ],
    ),
    (
        "air_conditioner",
        &[
            "air conditioner",
            "air conditioning",
            "ac",
            "klimaanlage",
            "klimageraet",
        ],
    ),
    (
        "tv",
        &["tv", "television", "telly", "fernseher", "fernsehgeraet"],
    ),
    ("kettle", &["kettle", "wasserkocher"]),
    ("toaster", &["toaster"]),
    // Rooms.
    ("kitchen", &["kitchen", "kueche"]),
    (
        "basement",
        &[
            "basement",
            "cellar",
            "keller",
            "kellerraum",
            "untergeschoss",
        ],
    ),
    (
        "living_room",
        &[
            "living room",
            "lounge",
            "sitting room",
            "wohnzimmer",
            "stube",
        ],
    ),
    ("bedroom", &["bedroom", "schlafzimmer"]),
    (
        "bathroom",
        &[
            "bathroom",
            "bath",
            "washroom",
            "badezimmer",
            "bad",
            "duschbad",
        ],
    ),
    (
        "laundry",
        &[
            "laundry",
            "laundry room",
            "utility room",
            "utility",
            "waschkueche",
            "waschraum",
            "hauswirtschaftsraum",
            "hwr",
        ],
    ),
    ("garage", &["garage"]),
    ("attic", &["attic", "loft", "dachboden", "speicher"]),
    ("garden", &["garden", "yard", "backyard", "garten"]),
    (
        "office",
        &["office", "study", "home office", "buero", "arbeitszimmer"],
    ),
    (
        "hallway",
        &["hallway", "hall", "corridor", "flur", "diele", "gang"],
    ),
    ("dining_room", &["dining room", "esszimmer"]),
    (
        "kids_room",
        &["kids room", "nursery", "children s room", "kinderzimmer"],
    ),
    ("guest_room", &["guest room", "gaestezimmer"]),
];

/// Lower case with German umlauts spelled out, other accents dropped and
/// invisible format characters removed.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if is_format(c) {
            continue;
        }
        // A combining diaeresis after a, o or u is an umlaut written in
        // two characters.
        if c == '\u{308}' {
            if matches!(prev, Some('a' | 'o' | 'u')) {
                out.push('e');
            }
            continue;
        }
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        for l in c.to_lowercase() {
            let mapped: &str = match l {
                'ä' => "ae",
                'ö' => "oe",
                'ü' => "ue",
                'ß' => "ss",
                'à' | 'á' | 'â' | 'ã' | 'å' => "a",
                'æ' => "ae",
                'ç' => "c",
                'è' | 'é' | 'ê' | 'ë' => "e",
                'ì' | 'í' | 'î' | 'ï' => "i",
                'ñ' => "n",
                'ò' | 'ó' | 'ô' | 'õ' | 'ø' => "o",
                'œ' => "oe",
                'ù' | 'ú' | 'û' => "u",
                'ý' | 'ÿ' => "y",
                _ => {
                    out.push(l);
                    prev = Some(l);
                    continue;
                }
            };
            out.push_str(mapped);
            prev = mapped.chars().last();
        }
    }
    out
}

/// Unicode format characters (category Cf) and other invisible marks that
/// can hide inside words: zero-width spaces and joiners, directional
/// marks and isolates, the BOM, soft hyphens, tag characters.
pub fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The light stemmer: common English and German endings are taken off
/// (repeatedly) while at least four letters remain; words with digits
/// (model codes) are kept as they are.
fn stem(w: &str) -> String {
    if w.chars().any(|c| c.is_ascii_digit()) {
        return w.to_owned();
    }
    let mut s = w.to_owned();
    loop {
        let Some(suffix) = ["en", "er", "es", "e", "n", "s"]
            .iter()
            .find(|suf| s.ends_with(**suf) && s.len() - suf.len() >= 4)
        else {
            return s;
        };
        s.truncate(s.len() - suffix.len());
    }
}

fn raw_words(s: &str) -> Vec<String> {
    fold(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The synonym table with every phrase folded and stemmed: (stems,
/// concept), longest phrases first.
static PHRASES: LazyLock<Vec<(Vec<String>, &'static str)>> = LazyLock::new(|| {
    let mut out: Vec<(Vec<String>, &'static str)> = CONCEPTS
        .iter()
        .flat_map(|(concept, phrases)| {
            phrases
                .iter()
                .map(move |p| (raw_words(p).iter().map(|w| stem(w)).collect(), *concept))
        })
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(b.0.len()));
    out
});

/// Single-word synonyms (stem → concept), for splitting compounds.
static SINGLE: LazyLock<Vec<(String, &'static str)>> = LazyLock::new(|| {
    PHRASES
        .iter()
        .filter(|(stems, _)| stems.len() == 1 && stems[0].len() >= 2)
        .map(|(stems, c)| (stems[0].clone(), *c))
        .collect()
});

fn single_concept(stem_: &str) -> Option<&'static str> {
    SINGLE.iter().find(|(s, _)| s == stem_).map(|(_, c)| *c)
}

/// One term of a phrase or a field.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Term {
    /// A known type or room.
    Concept(&'static str),
    /// Any other word (stemmed).
    Word(String),
}

/// The terms of `s`: synonym phrases become concepts, filler words go,
/// compounds with a known part add that part's concept. In a `query` such
/// a compound stands for its parts only (so "Küchenspülmaschine" asks for
/// a dishwasher in the kitchen); in a device's field it keeps its own word
/// too.
fn terms(s: &str, query: bool) -> Vec<Term> {
    let raw = raw_words(s);
    let stems: Vec<String> = raw.iter().map(|w| stem(w)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    'outer: while i < stems.len() {
        for (phrase, concept) in PHRASES.iter() {
            let n = phrase.len();
            if n > 1 && i + n <= stems.len() && stems[i..i + n] == phrase[..] {
                out.push(Term::Concept(concept));
                i += n;
                continue 'outer;
            }
        }
        let w = &raw[i];
        let st = &stems[i];
        i += 1;
        if STOP.contains(&w.as_str()) {
            continue;
        }
        if let Some(c) = single_concept(st) {
            out.push(Term::Concept(c));
            continue;
        }
        let parts = compound_parts(w);
        if !(query && !parts.is_empty()) {
            out.push(Term::Word(st.clone()));
        }
        out.extend(parts.into_iter().map(Term::Concept));
    }
    out
}

/// The concepts a German compound is made of, when one or both of its
/// parts is a known type or room ("kuechenspuelmaschine" → kitchen and
/// dishwasher, "einbauspuelmaschine" → dishwasher).
fn compound_parts(w: &str) -> Vec<&'static str> {
    if w.len() < 7 || !w.is_ascii() || w.chars().any(|c| c.is_ascii_digit()) {
        return Vec::new();
    }
    let mut best: Vec<&'static str> = Vec::new();
    for i in 3..=w.len() - 3 {
        let (left, right) = w.split_at(i);
        let part = |p: &str| {
            let st = stem(p);
            (st.len() >= 3).then(|| single_concept(&st)).flatten()
        };
        let right_c = part(right);
        let left_c = [left, left.strip_suffix('s').unwrap_or(left)]
            .iter()
            .find_map(|l| part(l));
        let found: Vec<&'static str> = [left_c, right_c].into_iter().flatten().collect();
        if found.len() > best.len() {
            best = found;
        }
    }
    best
}

fn word_matches(q: &str, h: &str) -> u32 {
    if q == h {
        2
    } else if q.len() >= 3
        && h.len() >= 3
        && (h.starts_with(q) || (q.starts_with(h) && h.len() >= 4))
    {
        1
    } else {
        0
    }
}

/// How well `term` is found in `field` (2 exact, 1 by its start, 0 not).
fn found_in(term: &Term, field: &[Term]) -> u32 {
    field
        .iter()
        .map(|h| match (term, h) {
            (Term::Concept(a), Term::Concept(b)) => 2 * u32::from(a == b),
            (Term::Word(a), Term::Word(b)) => word_matches(a, b),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// A phrase prepared once for scoring every candidate.
struct Query {
    /// The folded words, joined.
    folded: String,
    terms: Vec<Term>,
}

impl Query {
    fn new(phrase: &str) -> Query {
        Query {
            folded: raw_words(phrase).join(" "),
            terms: terms(phrase, true),
        }
    }
}

/// How well `phrase` names `c` (0: not at all).
pub fn score(phrase: &str, c: &Candidate) -> u32 {
    score_query(&Query::new(phrase), c)
}

fn score_query(prepared: &Query, c: &Candidate) -> u32 {
    let q = &prepared.folded;
    if q.is_empty() {
        return 0;
    }
    if *q == raw_words(&c.name).join(" ") {
        return EXACT;
    }
    let query = &prepared.terms;
    if query.is_empty() {
        return 0;
    }
    let field = |s: Option<&str>| s.map(|s| terms(s, false)).unwrap_or_default();
    let name = terms(&c.name, false);
    let kinds: Vec<Term> = c.kinds.iter().flat_map(|k| terms(k, false)).collect();
    let location = field(c.location.as_deref());
    let brand = field(c.brand.as_deref());
    let model = field(c.model.as_deref());
    let fields: [(&[Term], u32); 5] = [
        (&name, W_NAME),
        (&kinds, W_KIND),
        (&location, W_LOCATION),
        (&brand, W_BRAND),
        (&model, W_MODEL),
    ];
    let mut total = 0;
    for t in query {
        let best = fields
            .iter()
            .map(|(f, w)| found_in(t, f) * w / 2)
            .max()
            .unwrap_or(0);
        if best == 0 {
            // Every word must be accounted for.
            return 0;
        }
        total += best;
    }
    // A phrase that covers the whole name ("the dishwasher" for
    // "Dishwasher") beats one that names only part of it.
    let query_set: HashSet<&Term> = query.iter().collect();
    if !name.is_empty() && name.iter().all(|n| query_set.contains(n)) {
        total += 15;
    }
    total
}

/// Resolves `phrase` among `candidates`.
pub fn resolve(phrase: &str, candidates: &[Candidate]) -> Resolved {
    let ranked = rank(phrase, candidates);
    match ranked.as_slice() {
        [] => Resolved::None,
        [(_, one)] => Resolved::One(*one),
        [(a, first), (b, _), ..] if a > b => Resolved::One(*first),
        [(top, _), ..] => Resolved::Ambiguous(
            ranked
                .iter()
                .take_while(|(s, _)| s == top)
                .map(|(_, i)| *i)
                .collect(),
        ),
    }
}

/// The candidates matching `phrase` (score, index), best first; equal
/// scores by name.
pub fn rank(phrase: &str, candidates: &[Candidate]) -> Vec<(u32, usize)> {
    let query = Query::new(phrase);
    let mut out: Vec<(u32, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (score_query(&query, c), i))
        .filter(|(s, _)| *s > 0)
        .collect();
    out.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            candidates[a.1]
                .name
                .to_lowercase()
                .cmp(&candidates[b.1].name.to_lowercase())
                .then(candidates[a.1].id.cmp(&candidates[b.1].id))
        })
    });
    out
}

/// How a candidate is named in a spoken question: "the Dishwasher in the
/// Kitchen" (the last part of its location).
pub fn spoken(c: &Candidate) -> String {
    match c.location.as_deref().and_then(|l| l.rsplit('›').next()) {
        Some(room) if !room.trim().is_empty() => {
            format!("the {} in the {}", c.name.trim(), room.trim())
        }
        _ => format!("the {}", c.name.trim()),
    }
}

/// "a, b or c".
pub fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

/// The spoken question for an ambiguous phrase.
pub fn clarification(phrase: &str, candidates: &[Candidate], ids: &[usize]) -> String {
    const SHOWN: usize = 4;
    let mut names: Vec<String> = ids
        .iter()
        .take(SHOWN)
        .map(|&i| spoken(&candidates[i]))
        .collect();
    // Two devices of the same name in the same room: tell them apart by
    // brand or model when possible.
    let dupes: HashSet<String> = {
        let mut seen = HashSet::new();
        names
            .iter()
            .filter(|n| !seen.insert((*n).clone()))
            .cloned()
            .collect()
    };
    for (n, &i) in names.iter_mut().zip(ids) {
        if dupes.contains(n.as_str()) {
            let c = &candidates[i];
            if let Some(extra) = c.brand.as_deref().or(c.model.as_deref()) {
                n.push_str(&format!(" (the {} one)", extra.trim()));
            } else {
                n.push_str(&format!(" (number {})", c.id));
            }
        }
    }
    if ids.len() > SHOWN {
        format!(
            "{} devices match \"{phrase}\", for example {}. Which one do you mean?",
            ids.len(),
            or_list(&names)
        )
    } else {
        format!(
            "Several devices match \"{phrase}\": {}. Which one do you mean?",
            or_list(&names)
        )
    }
}

/// The spoken answer when nothing matches.
pub fn no_match(phrase: &str) -> String {
    format!(
        "No device matches \"{phrase}\". Say the device's name or room, or ask me to list \
         the devices."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: i64, name: &str, location: Option<&str>, kind: Option<&str>) -> Candidate {
        Candidate {
            id,
            name: name.into(),
            location: location.map(str::to_owned),
            brand: None,
            model: None,
            kinds: kind.map(|k| vec![k.to_owned()]).unwrap_or_default(),
        }
    }

    /// A household with devices named in English and German, one of them
    /// only by brand and type.
    fn house() -> Vec<Candidate> {
        vec![
            Candidate {
                brand: Some("Bosch".into()),
                model: Some("SMV4HCX48E".into()),
                ..dev(1, "Dishwasher", Some("House › Kitchen"), None)
            },
            dev(2, "Waschmaschine", Some("Haus › Keller"), None),
            dev(3, "Fridge", Some("House › Kitchen"), Some("Refrigerator")),
            Candidate {
                brand: Some("Miele".into()),
                ..dev(4, "Miele T1", Some("Haus › Keller"), Some("Wäschetrockner"))
            },
            dev(5, "Kaffeevollautomat", Some("Haus › Küche"), None),
            dev(
                6,
                "Basement freezer",
                Some("House › Basement"),
                Some("Freezer"),
            ),
            dev(7, "Garage freezer", Some("House › Garage"), Some("Freezer")),
            dev(8, "TV", Some("House › Living room"), None),
        ]
    }

    fn one(phrase: &str) -> i64 {
        let h = house();
        match resolve(phrase, &h) {
            Resolved::One(i) => h[i].id,
            other => panic!("{phrase:?}: {other:?}"),
        }
    }

    #[test]
    fn folding_spells_out_umlauts_and_drops_invisible_characters() {
        assert_eq!(
            fold("Spülmaschine in der Küche"),
            "spuelmaschine in der kueche"
        );
        assert_eq!(fold("Straße"), "strasse");
        assert_eq!(fold("Cafe\u{301} Crème"), "cafe creme");
        assert_eq!(fold("Ku\u{308}che"), "kueche");
        assert_eq!(fold("Wasch\u{200b}maschine"), "waschmaschine");
        assert_eq!(fold("ÄÖÜ"), "aeoeue");
    }

    #[test]
    fn stemming_brings_plurals_and_cases_together() {
        assert_eq!(stem("dishwashers"), stem("dishwasher"));
        assert_eq!(stem("waschmaschinen"), stem("waschmaschine"));
        assert_eq!(stem("kuechen"), stem("kueche"));
        assert_eq!(stem("fridges"), stem("fridge"));
        assert_eq!(stem("smv4hcx48e"), "smv4hcx48e", "model codes stay");
        assert_eq!(stem("oven"), "oven", "short words stay");
    }

    #[test]
    fn english_type_and_room_phrases() {
        assert_eq!(one("the dishwasher"), 1);
        assert_eq!(one("Dishwasher"), 1);
        assert_eq!(one("dishwasher in the kitchen"), 1);
        assert_eq!(one("kitchen dishwasher"), 1);
        assert_eq!(one("the dishwashers"), 1);
        assert_eq!(one("the dish washer"), 1);
        assert_eq!(one("my Bosch dishwasher"), 1);
        assert_eq!(one("SMV4"), 1, "the start of a model code");
        assert_eq!(one("the washing machine in the basement"), 2);
        assert_eq!(one("the washer"), 2);
        assert_eq!(one("the dryer in the cellar"), 4);
        assert_eq!(one("tumble dryer"), 4);
        assert_eq!(one("the refrigerator"), 3);
        assert_eq!(one("kitchen fridge"), 3);
        assert_eq!(one("the coffee machine"), 5);
        assert_eq!(one("garage freezer"), 7);
        assert_eq!(one("the freezer in the garage"), 7);
        assert_eq!(one("the television in the living room"), 8);
        assert_eq!(one("living room TV"), 8);
    }

    #[test]
    fn german_type_and_room_phrases() {
        assert_eq!(one("Spülmaschine in der Küche"), 1);
        assert_eq!(one("die Spuelmaschine"), 1);
        assert_eq!(one("den Geschirrspüler"), 1);
        assert_eq!(one("Küchenspülmaschine"), 1, "a compound of room and type");
        assert_eq!(one("die Waschmaschine im Keller"), 2);
        assert_eq!(one("Waschmaschinen"), 2);
        assert_eq!(one("der Trockner im Keller"), 4);
        assert_eq!(one("den Wäschetrockner"), 4);
        assert_eq!(one("Waeschetrockner"), 4);
        assert_eq!(one("der Kühlschrank in der Küche"), 3);
        assert_eq!(one("die Kaffeemaschine"), 5);
        assert_eq!(one("die Gefriertruhe in der Garage"), 7);
        assert_eq!(one("der Fernseher im Wohnzimmer"), 8);
        assert_eq!(one("Kellerwaschmaschine"), 2);
    }

    #[test]
    fn ambiguous_phrases_ask_which_device() {
        let h = house();
        let Resolved::Ambiguous(ids) = resolve("the freezer", &h) else {
            panic!("{:?}", resolve("the freezer", &h));
        };
        let names: Vec<i64> = ids.iter().map(|&i| h[i].id).collect();
        assert_eq!(names, [6, 7]);
        let q = clarification("the freezer", &h, &ids);
        assert_eq!(
            q,
            "Several devices match \"the freezer\": the Basement freezer in the Basement or \
             the Garage freezer in the Garage. Which one do you mean?"
        );
        assert!(!q.contains("http") && !q.contains('*'));
        // Everything in the kitchen.
        let Resolved::Ambiguous(ids) = resolve("in der Küche", &h) else {
            panic!()
        };
        assert_eq!(ids.len(), 3);
        // Two dishwashers: the room decides, the type alone does not.
        let mut two = h.clone();
        two.push(dev(9, "Dishwasher", Some("House › Basement"), None));
        assert!(
            matches!(resolve("the dishwasher", &two), Resolved::Ambiguous(ref v) if v.len() == 2)
        );
        assert!(
            matches!(resolve("Spülmaschine im Keller", &two), Resolved::One(i) if two[i].id == 9)
        );
        assert!(
            matches!(resolve("dishwasher in the kitchen", &two), Resolved::One(i) if two[i].id == 1)
        );
        // The same name in the same room: told apart by brand or number.
        let same = vec![
            dev(1, "Radio", Some("Kitchen"), None),
            Candidate {
                brand: Some("Sonos".into()),
                ..dev(2, "Radio", Some("Kitchen"), None)
            },
        ];
        let Resolved::Ambiguous(ids) = resolve("radio", &same) else {
            panic!()
        };
        let q = clarification("radio", &same, &ids);
        assert!(
            q.contains("(number 1)") && q.contains("(the Sonos one)"),
            "{q}"
        );
        // Many: a count and a few examples.
        let many: Vec<Candidate> = (1..=7)
            .map(|i| dev(i, &format!("Lamp {i}"), None, Some("Lamp")))
            .collect();
        let Resolved::Ambiguous(ids) = resolve("lamp", &many) else {
            panic!()
        };
        let q = clarification("lamp", &many, &ids);
        assert!(
            q.starts_with("7 devices match \"lamp\", for example"),
            "{q}"
        );
    }

    #[test]
    fn nothing_matching_is_said_plainly() {
        let h = house();
        for phrase in [
            "toaster",
            "the dishwasher in the garage",
            "Spülmaschine im Bad",
            // The sink is not the dishwasher.
            "Spüle",
            "die Spüle in der Küche",
            "",
            "the",
        ] {
            assert_eq!(resolve(phrase, &h), Resolved::None, "{phrase:?}");
        }
        assert_eq!(
            no_match("toaster"),
            "No device matches \"toaster\". Say the device's name or room, or ask me to list \
             the devices."
        );
        // A type alone never matches another type.
        assert_eq!(score("washing machine", &house()[0]), 0);
        assert_eq!(score("fridge", &house()[0]), 0);
    }

    #[test]
    fn spoken_lists() {
        assert_eq!(or_list(&["a".into()]), "a");
        assert_eq!(or_list(&["a".into(), "b".into(), "c".into()]), "a, b or c");
        assert_eq!(
            spoken(&dev(1, "Fridge", Some("House › Kitchen"), None)),
            "the Fridge in the Kitchen"
        );
        assert_eq!(spoken(&dev(1, "Fridge", None, None)), "the Fridge");
    }
}
