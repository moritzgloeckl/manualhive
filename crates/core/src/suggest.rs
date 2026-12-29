//! Inbox suggestions: brand, model, device type and document type guessed
//! from a document's file name, its PDF metadata and its first pages' text.
//!
//! Pure heuristics, no AI and no network:
//! - **Brand**: a built-in list of appliance/electronics brands (plus the
//!   household's own brands from the database), matched on
//!   [`normalize_brand`] keys over 1–3 word windows, so "Robert Bosch GmbH"
//!   finds Bosch. Brands that are also common words ("Sharp", "Jura") or very
//!   short ("LG", "HP") only count in running text when capitalised.
//! - **Model**: model-number-shaped tokens (letters and digits, 4–20
//!   characters after [`normalize_model`], not units, standards, versions or
//!   postal codes) after a label ("Model", "Typ", "Modell", "E-Nr", …),
//!   right after a brand mention, in the file name, or repeated in the text.
//! - **Device type**: a keyword dictionary in English, German and French
//!   ("dishwasher", "Geschirrspüler", "lave-vaisselle", …).
//! - **Document type**: keywords ("quick start", "Kurzanleitung", "service
//!   manual", "Datenblatt", "warranty", …) in the file name, the PDF title and
//!   the beginning of the first page.
//!
//! Every suggestion carries a confidence (0–1) and a human-readable reason.
//! Several independent sources agreeing raise the confidence.

use std::collections::HashMap;

use serde::Serialize;

use crate::DocType;
use crate::normalize::{fold_char, normalize_brand, normalize_model};

/// One suggested value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// Display value (brand name, model as written, English device type
    /// label, or a [`DocType`] string).
    pub value: String,
    /// Comparison key: normalized brand/model, else the value.
    pub key: String,
    /// 0..=1, two decimals.
    pub confidence: f64,
    /// Strongest source: `filename`, `pdf_metadata` or `text`.
    pub source: &'static str,
    /// Why, in plain words.
    pub reason: String,
}

/// All suggestions for one document (each may be missing).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Suggestions {
    pub brand: Option<Suggestion>,
    pub model: Option<Suggestion>,
    pub device_type: Option<Suggestion>,
    pub doc_type: Option<Suggestion>,
}

impl Suggestions {
    pub fn is_empty(&self) -> bool {
        self.brand.is_none()
            && self.model.is_none()
            && self.device_type.is_none()
            && self.doc_type.is_none()
    }
}

/// What the suggester looks at.
#[derive(Debug, Clone, Default)]
pub struct SuggestInput<'a> {
    pub filename: &'a str,
    /// PDF document information as (field, value), e.g. `("Title", "…")`.
    /// Title, Subject, Keywords and Author are used; Creator/Producer name
    /// software, not products, and are ignored.
    pub metadata: Vec<(&'a str, &'a str)>,
    /// Text of the first page(s).
    pub text: &'a str,
    /// Brand names known to the household (from the database), in addition
    /// to the built-in list.
    pub extra_brands: Vec<&'a str>,
}

/// Characters of page text looked at.
const MAX_TEXT: usize = 8000;
/// Characters at the start of the text searched for document-type keywords
/// (the cover title; later text mentions warranty, installation, … anyway).
const DOC_TYPE_TEXT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Src {
    Filename,
    Title,
    Author,
    Text,
}

impl Src {
    fn api(self) -> &'static str {
        match self {
            Src::Filename => "filename",
            Src::Title | Src::Author => "pdf_metadata",
            Src::Text => "text",
        }
    }
    fn place(self) -> &'static str {
        match self {
            Src::Filename => "the file name",
            Src::Title => "the PDF title",
            Src::Author => "the PDF author",
            Src::Text => "the first page",
        }
    }
}

/// Built-in brands: display names. Keys are their [`normalize_brand`] form.
const BRANDS: &[&str] = &[
    "Bosch",
    "Siemens",
    "Neff",
    "Gaggenau",
    "Constructa",
    "Balay",
    "Miele",
    "AEG",
    "Electrolux",
    "Zanussi",
    "Bauknecht",
    "Whirlpool",
    "Indesit",
    "Hotpoint",
    "Ariston",
    "Privileg",
    "Beko",
    "Grundig",
    "Blomberg",
    "Samsung",
    "LG",
    "Liebherr",
    "Haier",
    "Candy",
    "Hoover",
    "Smeg",
    "Gorenje",
    "Asko",
    "Amica",
    "Teka",
    "Fagor",
    "Brandt",
    "De Dietrich",
    "Sauter",
    "Rosières",
    "Thomson",
    "Hisense",
    "Sharp",
    "Panasonic",
    "Sony",
    "Philips",
    "Toshiba",
    "Hitachi",
    "TCL",
    "Vestel",
    "Telefunken",
    "Blaupunkt",
    "Medion",
    "Loewe",
    "Metz",
    "Technics",
    "Yamaha",
    "Denon",
    "Marantz",
    "Onkyo",
    "Pioneer",
    "Sonos",
    "Bose",
    "JBL",
    "Sennheiser",
    "Teufel",
    "Canon",
    "Epson",
    "Brother",
    "HP",
    "Kyocera",
    "Lexmark",
    "Xerox",
    "Ricoh",
    "Nikon",
    "Fujifilm",
    "Olympus",
    "GoPro",
    "DJI",
    "Garmin",
    "Apple",
    "Google",
    "Amazon",
    "Xiaomi",
    "Huawei",
    "Motorola",
    "Nokia",
    "Gigaset",
    "AVM",
    "TP-Link",
    "Netgear",
    "Ubiquiti",
    "Asus",
    "Acer",
    "Lenovo",
    "Dell",
    "Logitech",
    "De'Longhi",
    "Jura",
    "Saeco",
    "Melitta",
    "Krups",
    "Nespresso",
    "Rowenta",
    "Tefal",
    "Moulinex",
    "SEB",
    "Braun",
    "Kenwood",
    "KitchenAid",
    "Russell Hobbs",
    "WMF",
    "Severin",
    "Sage",
    "Breville",
    "Ninja",
    "Cuisinart",
    "Tchibo",
    "Clatronic",
    "Unold",
    "Graef",
    "Gastroback",
    "Vorwerk",
    "Thermomix",
    "Dyson",
    "Kärcher",
    "Vileda",
    "Shark",
    "iRobot",
    "Roborock",
    "Ecovacs",
    "Dreame",
    "Eufy",
    "Rommelsbacher",
    "Daikin",
    "Mitsubishi Electric",
    "Fujitsu",
    "Viessmann",
    "Vaillant",
    "Buderus",
    "Junkers",
    "Wolf",
    "Stiebel Eltron",
    "Nibe",
    "Weishaupt",
    "Remeha",
    "Atlantic",
    "Thermor",
    "Honeywell",
    "Danfoss",
    "Tado",
    "Netatmo",
    "Eurotronic",
    "Homematic",
    "Grohe",
    "Hansgrohe",
    "Geberit",
    "Makita",
    "Metabo",
    "DeWalt",
    "Black+Decker",
    "Einhell",
    "Festool",
    "Hilti",
    "Ryobi",
    "Milwaukee",
    "Gardena",
    "Husqvarna",
    "Stihl",
    "Worx",
    "Weber",
    "Oral-B",
    "Remington",
    "Babyliss",
    "Withings",
    "Fitbit",
    "Polar",
    "Suunto",
    "Ring",
    "Arlo",
    "Reolink",
    "Somfy",
    "Hörmann",
];

/// Brands that are also everyday words (EN/DE/FR) or very short: in running
/// text they only count when written with a capital letter (and short ones
/// in capitals).
const AMBIGUOUS_BRANDS: &[&str] = &[
    "sharp", "candy", "hoover", "apple", "google", "amazon", "jura", "braun", "sage", "ninja",
    "shark", "wolf", "polar", "ring", "atlantic", "sauter", "brandt", "weber", "metz", "thomson",
    "privileg", "nibe", "graef",
];

/// Labels that precede a model number (folded, without trailing `:`/`.`).
const MODEL_LABELS: &[&str] = &[
    "model",
    "modell",
    "modele",
    "modelo",
    "modello",
    "mod",
    "typ",
    "type",
    "typenbezeichnung",
    "typbezeichnung",
    "modellnummer",
    "modelnumber",
    "e-nr",
    "enr",
    "e.-nr",
    "e.nr",
    "ref",
    "reference",
    "referenz",
    "model-nr",
    "model-no",
    "modelno",
    "modelnr",
    "produktnummer",
    "product",
    "artikel",
    "art-nr",
    "art.-nr",
    "artnr",
];
/// Words that may sit between a label and the value ("Model No.: X").
const LABEL_FILLERS: &[&str] = &[
    "no",
    "nr",
    "number",
    "nummer",
    "numero",
    "num",
    "#",
    "code",
    "name",
    "bezeichnung",
    "de",
];

/// Device types: English label and folded keywords (EN/DE/FR). Keywords of
/// 6+ characters match at a word start (inflections, compounds such as
/// "Geschirrspülers"); shorter ones match whole words only.
const DEVICE_TYPES: &[(&str, &[&str])] = &[
    (
        "Dishwasher",
        &[
            "dishwasher",
            "dish washer",
            "geschirrspuler",
            "geschirrspulmaschine",
            "spulmaschine",
            "lave vaisselle",
        ],
    ),
    (
        "Washer dryer",
        &[
            "washer dryer",
            "waschtrockner",
            "lavante sechante",
            "lave linge sechant",
        ],
    ),
    (
        "Washing machine",
        &[
            "washing machine",
            "waschmaschine",
            "waschvollautomat",
            "lave linge",
            "machine a laver",
        ],
    ),
    (
        "Tumble dryer",
        &[
            "tumble dryer",
            "dryer",
            "dryers",
            "trockner",
            "warmepumpentrockner",
            "waschetrockner",
            "seche linge",
        ],
    ),
    (
        "Fridge freezer",
        &[
            "fridge freezer",
            "kuhl gefrier",
            "kuhlgefrierkombination",
            "refrigerateur congelateur",
        ],
    ),
    (
        "Refrigerator",
        &[
            "refrigerator",
            "fridge",
            "kuhlschrank",
            "refrigerateur",
            "frigo",
        ],
    ),
    (
        "Freezer",
        &[
            "freezer",
            "gefrierschrank",
            "gefriertruhe",
            "gefriergerat",
            "congelateur",
        ],
    ),
    (
        "Oven",
        &[
            "oven",
            "ovens",
            "backofen",
            "einbaubackofen",
            "dampfbackofen",
            "herd",
            "four encastrable",
            "cuisiniere",
        ],
    ),
    (
        "Hob",
        &[
            "hob",
            "hobs",
            "cooktop",
            "kochfeld",
            "induktionskochfeld",
            "plaque de cuisson",
            "table de cuisson",
            "table induction",
        ],
    ),
    ("Microwave", &["microwave", "mikrowelle", "micro ondes"]),
    (
        "Cooker hood",
        &[
            "cooker hood",
            "range hood",
            "extractor hood",
            "dunstabzug",
            "abzugshaube",
            "hotte",
        ],
    ),
    (
        "Coffee machine",
        &[
            "coffee machine",
            "coffee maker",
            "espresso machine",
            "kaffeevollautomat",
            "kaffeemaschine",
            "espressomaschine",
            "kaffeeautomat",
            "machine a cafe",
            "cafetiere",
            "expresso",
        ],
    ),
    ("Kettle", &["kettle", "wasserkocher", "bouilloire"]),
    ("Toaster", &["toaster", "grille pain"]),
    (
        "Food processor",
        &[
            "food processor",
            "kuchenmaschine",
            "blender",
            "standmixer",
            "robot culinaire",
            "mixeur",
        ],
    ),
    (
        "Robot vacuum",
        &[
            "robot vacuum",
            "saugroboter",
            "staubsaugerroboter",
            "robot aspirateur",
            "robotic vacuum",
        ],
    ),
    (
        "Vacuum cleaner",
        &["vacuum cleaner", "staubsauger", "akkusauger", "aspirateur"],
    ),
    (
        "Air conditioner",
        &[
            "air conditioner",
            "air conditioning",
            "klimaanlage",
            "klimagerat",
            "climatiseur",
        ],
    ),
    ("Heat pump", &["heat pump", "warmepumpe", "pompe a chaleur"]),
    (
        "Boiler",
        &[
            "boiler",
            "heizkessel",
            "gastherme",
            "brennwertkessel",
            "brennwerttherme",
            "chaudiere",
            "water heater",
            "durchlauferhitzer",
            "warmwasserspeicher",
            "chauffe eau",
        ],
    ),
    (
        "Thermostat",
        &["thermostat", "heizkorperthermostat", "raumthermostat"],
    ),
    (
        "Dehumidifier",
        &[
            "dehumidifier",
            "luftentfeuchter",
            "entfeuchter",
            "deshumidificateur",
        ],
    ),
    (
        "Air purifier",
        &["air purifier", "luftreiniger", "purificateur"],
    ),
    (
        "Television",
        &[
            "television",
            "fernseher",
            "fernsehgerat",
            "televiseur",
            "smart tv",
        ],
    ),
    (
        "Printer",
        &["printer", "drucker", "imprimante", "multifunktionsdrucker"],
    ),
    ("Router", &["router", "routeur", "fritzbox", "fritz box"]),
    ("Camera", &["camera", "kamera", "appareil photo"]),
    (
        "Lawn mower",
        &[
            "lawn mower",
            "lawnmower",
            "rasenmaher",
            "mahroboter",
            "tondeuse",
        ],
    ),
    (
        "Drill",
        &[
            "drill",
            "drills",
            "bohrmaschine",
            "akkuschrauber",
            "bohrschrauber",
            "perceuse",
        ],
    ),
    (
        "Hair dryer",
        &["hair dryer", "haartrockner", "fohn", "seche cheveux"],
    ),
    (
        "Electric toothbrush",
        &["toothbrush", "zahnburste", "brosse a dents"],
    ),
    ("Soundbar", &["soundbar"]),
    ("Headphones", &["headphones", "kopfhorer", "earbuds"]),
];

/// Document types and their folded keywords. More specific types come
/// first; a generic "manual" match is dropped when a specific type matched
/// in the same source ("Service Manual" is a service manual).
const DOC_TYPES: &[(DocType, &[&str])] = &[
    (
        DocType::QuickGuide,
        &[
            "quick start",
            "quickstart",
            "quick guide",
            "quick reference",
            "getting started",
            "kurzanleitung",
            "schnellstart",
            "kurzubersicht",
            "guide de demarrage",
            "demarrage rapide",
            "guide rapide",
        ],
    ),
    (
        DocType::ServiceManual,
        &[
            "service manual",
            "repair manual",
            "service guide",
            "servicehandbuch",
            "serviceanleitung",
            "reparaturanleitung",
            "manuel de service",
            "manuel de reparation",
        ],
    ),
    (
        DocType::SpecSheet,
        &[
            "spec sheet",
            "specification sheet",
            "specifications",
            "datasheet",
            "data sheet",
            "product fiche",
            "produktdatenblatt",
            "datenblatt",
            "fiche technique",
            "fiche produit",
        ],
    ),
    (
        DocType::Installation,
        &[
            "installation instructions",
            "installation guide",
            "installation manual",
            "installation",
            "montageanleitung",
            "installationsanleitung",
            "aufstellanleitung",
            "einbauanleitung",
            "notice dinstallation",
            "guide dinstallation",
        ],
    ),
    (
        DocType::Warranty,
        &["warranty", "guarantee", "garantie", "gewahrleistung"],
    ),
    (
        DocType::Safety,
        &[
            "safety instructions",
            "safety information",
            "sicherheitshinweise",
            "consignes de securite",
        ],
    ),
    (
        DocType::Receipt,
        &[
            "receipt",
            "invoice",
            "rechnung",
            "kassenbon",
            "kassenbeleg",
            "quittung",
            "facture",
            "ticket de caisse",
        ],
    ),
    (
        DocType::PartsDiagram,
        &[
            "parts list",
            "spare parts",
            "exploded view",
            "ersatzteilliste",
            "explosionszeichnung",
            "vue eclatee",
            "pieces detachees",
        ],
    ),
    (
        DocType::Manual,
        &[
            "manual",
            "manuals",
            "user guide",
            "owners manual",
            "instructions",
            "instruction manual",
            "operating instructions",
            "gebrauchsanleitung",
            "bedienungsanleitung",
            "betriebsanleitung",
            "gebrauchsanweisung",
            "benutzerhandbuch",
            "handbuch",
            "anleitung",
            "mode demploi",
            "notice dutilisation",
            "manuel",
            "guide dutilisation",
        ],
    ),
];

/// Units after a number: "230V", "1200W", "60cm" are not models.
const UNITS: &[&str] = &[
    "V", "W", "KW", "KWH", "WH", "HZ", "KHZ", "MHZ", "GHZ", "MM", "CM", "M", "KM", "KG", "G", "MG",
    "L", "ML", "MAH", "AH", "BAR", "PSI", "RPM", "UPM", "DB", "DBA", "MIN", "H", "S", "MS", "A",
    "MA", "VA", "VAC", "VDC", "PCS", "X", "IN", "INCH", "MP", "GB", "TB", "MB", "KB", "C", "F",
    "K", "LM", "PX", "P", "I", "BIT", "ST", "STK", "ND", "RD", "TH",
];
/// Standards and other number prefixes that are not models ("EN60335",
/// "ISO9001", "IP44", "USB3").
const NOT_MODEL_PREFIXES: &[&str] = &[
    "ISO", "DIN", "EN", "IEC", "IEEE", "VDE", "ANSI", "EAN", "GTIN", "UPC", "PAGE", "SEITE", "FIG",
    "ABB", "TAB", "IP", "IPX", "USB", "HDMI", "MP", "COVID", "REV", "VER", "VERSION", "ART", "NR",
    "NO", "TEL", "FAX", "PLZ", "CE", "UKCA", "WEEE", "ROHS", "E", "F", "ERR",
];

/// File extensions: "123456.jpg" (from "IMG_123456.jpg.pdf") is a file
/// name, not a model.
const FILE_EXTENSIONS: &[&str] = &[
    "pdf", "jpg", "jpeg", "png", "webp", "tif", "tiff", "heic", "heif", "gif", "bmp", "doc",
    "docx", "odt", "txt", "rtf", "htm", "html", "zip", "xml", "json", "csv",
];

fn has_file_extension(raw: &str) -> bool {
    raw.rsplit_once('.')
        .is_some_and(|(_, ext)| FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        fold_char(c, &mut out);
    }
    out
}

/// A word for brand/keyword matching.
#[derive(Debug)]
struct Word {
    raw: String,
    folded: String,
}

fn words(s: &str) -> Vec<Word> {
    // Split on anything that is not a letter/digit/apostrophe/dot.
    s.split(|c: char| !(c.is_alphanumeric() || matches!(c, '\'' | '’' | '.')))
        .map(|w| w.trim_matches('.'))
        .filter(|w| !w.is_empty())
        .filter_map(|w| {
            let folded = fold(w);
            let folded = folded.trim().to_owned();
            (!folded.is_empty()).then(|| Word {
                raw: w.to_owned(),
                folded,
            })
        })
        .collect()
}

/// A token for model detection (keeps `-`, `/`, `.` inside).
#[derive(Debug)]
struct Token {
    raw: String,
    lower: String,
    /// A hyphen-separated part of the preceding whole token.
    part: bool,
}

fn tokens(s: &str) -> Vec<Token> {
    s.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '_' | ':'
                    | ','
                    | ';'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '"'
                    | '«'
                    | '»'
                    | '|'
                    | '='
            )
    })
    .map(|t| {
        t.trim_matches(|c: char| {
            matches!(
                c,
                '.' | '-' | '/' | '\'' | '’' | '®' | '™' | '©' | '*' | '!' | '?'
            )
        })
    })
    .filter(|t| !t.is_empty())
    .flat_map(|t| {
        // "siemens-wm14n2g1-anleitung": the parts too (a hyphenated model
        // such as "KGN-39" stays whole as well).
        let parts: Vec<&str> = if t.contains('-') {
            t.split('-').filter(|p| !p.is_empty()).collect()
        } else {
            Vec::new()
        };
        std::iter::once((t, false)).chain(parts.into_iter().map(|p| (p, true)))
    })
    .map(|(t, part)| Token {
        raw: t.to_owned(),
        lower: fold(t).replace(' ', ""),
        part,
    })
    .collect()
}

/// Whether `raw` looks like a model number. `loose` (after a label) also
/// accepts all-digit and shorter values.
pub(crate) fn looks_like_model(raw: &str, loose: bool) -> Option<String> {
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | '.' | '+'))
    {
        return None;
    }
    if has_file_extension(raw) {
        return None;
    }
    // Placeholders for a model series: "WM..N...", "WM14…", "KG39-xxx".
    let lower = raw.to_ascii_lowercase();
    if raw.contains("..") || lower.ends_with("xxx") || lower.contains("-xx") {
        return None;
    }
    let key = normalize_model(raw).replace('+', "");
    let (min_len, min_digits, min_letters) = if loose { (3, 1, 0) } else { (4, 2, 1) };
    let digits = key.chars().filter(char::is_ascii_digit).count();
    let letters = key.chars().filter(char::is_ascii_alphabetic).count();
    if key.len() < min_len || key.len() > 20 || digits < min_digits || letters < min_letters {
        return None;
    }
    if letters == 0 && (key.len() > 12 || key.len() < 4) {
        return None; // phone/serial-like digit runs, tiny numbers
    }
    // Number + unit ("230V", "60CM", "1,5KW"), dimensions ("60X60").
    let rest = key.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() < key.len() && UNITS.contains(&rest) {
        return None;
    }
    if let Some((a, b)) = key.split_once('X')
        && !a.is_empty()
        && !b.is_empty()
        && a.chars().all(|c| c.is_ascii_digit())
        && b.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    // Standards, ratings, page/figure refs: prefix + digits only.
    let letters_prefix: String = key.chars().take_while(char::is_ascii_alphabetic).collect();
    let tail = &key[letters_prefix.len()..];
    if !letters_prefix.is_empty()
        && !tail.is_empty()
        && tail.chars().all(|c| c.is_ascii_digit())
        && NOT_MODEL_PREFIXES.contains(&letters_prefix.as_str())
    {
        return None;
    }
    // Versions ("V1.2.3", "v2.0").
    if (raw.starts_with('v') || raw.starts_with('V'))
        && raw.contains('.')
        && raw[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return None;
    }
    // Decimal numbers and dates ("1.5", "01.03.2024", "2024-03-01").
    if letters == 0 && raw.chars().any(|c| matches!(c, '.' | '-' | '/')) {
        return None;
    }
    // Postal codes ("D-81739").
    let b = raw.as_bytes();
    if b.len() >= 6
        && b[0].is_ascii_alphabetic()
        && b[1] == b'-'
        && b[2..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    Some(key)
}

fn is_upper_letters(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len()) && s.chars().all(|c| c.is_ascii_uppercase())
}

/// A model split into short parts at `toks[i]`: 1–3 capital letters, 3–5
/// digits and optionally 1–3 capital letters ("G 7100 SC", "WM 1400").
/// Returns the key and the text as written.
fn spaced_model(toks: &[Token], i: usize) -> Option<(String, String)> {
    let head = toks.get(i)?;
    let num = toks.get(i + 1)?;
    if head.part
        || num.part
        || !is_upper_letters(&head.raw, 3)
        || !(3..=5).contains(&num.raw.len())
        || !num.raw.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut parts = vec![head.raw.as_str(), num.raw.as_str()];
    if let Some(tail) = toks.get(i + 2)
        && !tail.part
        && is_upper_letters(&tail.raw, 3)
    {
        parts.push(tail.raw.as_str());
    }
    let joined: String = parts.concat();
    let key = looks_like_model(&joined, false)?;
    Some((key, parts.join(" ")))
}

#[derive(Debug, Clone)]
struct Candidate {
    display: String,
    score: f64,
    best_src: Src,
    reason: String,
    sources: Vec<Src>,
    count: usize,
}

/// Collects scored candidates per key; several sources raise the score.
#[derive(Debug, Default)]
struct Board {
    map: HashMap<String, Candidate>,
}

impl Board {
    fn add(&mut self, key: &str, display: &str, score: f64, src: Src, reason: String) {
        let c = self.map.entry(key.to_owned()).or_insert_with(|| Candidate {
            display: display.to_owned(),
            score: 0.0,
            best_src: src,
            reason: String::new(),
            sources: Vec::new(),
            count: 0,
        });
        c.count += 1;
        if !c.sources.contains(&src) {
            c.sources.push(src);
        }
        if score > c.score {
            c.score = score;
            c.best_src = src;
            c.reason = reason;
            if src != Src::Text {
                c.display = display.to_owned();
            }
        }
    }

    fn best(self) -> Option<(String, Candidate)> {
        self.map
            .into_iter()
            .map(|(k, mut c)| {
                let extra = c.sources.len().saturating_sub(1) as f64;
                if extra > 0.0 {
                    c.reason.push_str(&format!(
                        "; also in {}",
                        c.sources
                            .iter()
                            .filter(|s| **s != c.best_src)
                            .map(|s| s.place())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                c.score = (c.score + 0.1 * extra).min(0.95);
                (k, c)
            })
            .max_by(|a, b| {
                a.1.score
                    .total_cmp(&b.1.score)
                    .then(a.1.count.cmp(&b.1.count))
                    // deterministic on ties
                    .then(b.0.cmp(&a.0))
            })
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn finish(best: Option<(String, Candidate)>) -> Option<Suggestion> {
    best.map(|(key, c)| Suggestion {
        value: c.display,
        key,
        confidence: round2(c.score),
        source: c.best_src.api(),
        reason: c.reason,
    })
}

struct BrandTable {
    /// key → (display, ambiguous)
    known: HashMap<String, (String, bool)>,
}

impl BrandTable {
    fn new(extra: &[&str]) -> Self {
        let mut known = HashMap::new();
        for name in BRANDS.iter().copied().chain(extra.iter().copied()) {
            let key = normalize_brand(name);
            if key.len() < 2 {
                continue;
            }
            let ambiguous = AMBIGUOUS_BRANDS.contains(&key.as_str()) || key.len() <= 3;
            known
                .entry(key)
                .or_insert_with(|| (name.trim().to_owned(), ambiguous));
        }
        BrandTable { known }
    }
}

/// A brand mention: (key, display, first word index, word count).
struct BrandHit {
    key: String,
    display: String,
    end_raw: String,
}

fn brand_hits(table: &BrandTable, text: &str, strict_case: bool) -> Vec<BrandHit> {
    let ws = words(text);
    let mut hits = Vec::new();
    let mut i = 0;
    while i < ws.len() {
        let mut matched = 0;
        for n in (1..=3).rev() {
            if i + n > ws.len() {
                continue;
            }
            let window: Vec<&str> = ws[i..i + n].iter().map(|w| w.raw.as_str()).collect();
            let key = normalize_brand(&window.join(" "));
            let Some((display, ambiguous)) = table.known.get(&key) else {
                continue;
            };
            if strict_case && *ambiguous {
                let first = ws[i].raw.as_str();
                let capital = first.chars().next().is_some_and(char::is_uppercase);
                let short_upper = key.len() > 3 || first.chars().all(|c| !c.is_lowercase());
                if !capital || !short_upper {
                    continue;
                }
            }
            hits.push(BrandHit {
                key,
                display: display.clone(),
                end_raw: ws[i + n - 1].raw.clone(),
            });
            matched = n;
            break;
        }
        i += matched.max(1);
    }
    hits
}

/// Lines of text taken as the cover (first page title block).
const COVER_LINES: usize = 8;

/// How often `word` occurs in `text` with no letter or digit right before
/// or after it ("XJ6N" in "XJ6N/XJ6NA" counts, in "XJ6NA" not).
fn word_occurrences(text: &str, word: &str) -> usize {
    text.match_indices(word)
        .filter(|&(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + word.len()..].chars().next();
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        })
        .count()
}

/// Suggests brand, model, device type and document type.
pub fn suggest(input: &SuggestInput<'_>) -> Suggestions {
    let table = BrandTable::new(&input.extra_brands);
    let stem = strip_extension(input.filename);
    let text: String = input.text.chars().take(MAX_TEXT).collect();
    let mut sources: Vec<(Src, &str)> = vec![(Src::Filename, stem)];
    for (field, value) in &input.metadata {
        let src = match field.to_ascii_lowercase().as_str() {
            "title" | "subject" | "keywords" => Src::Title,
            "author" => Src::Author,
            _ => continue,
        };
        if !value.trim().is_empty() {
            sources.push((src, value));
        }
    }
    sources.push((Src::Text, &text));

    // ---------------------------------------------------------------- brand
    let mut brands = Board::default();
    let mut brand_ends: Vec<(Src, String)> = Vec::new();
    for (src, s) in &sources {
        let hits = brand_hits(&table, s, *src == Src::Text);
        let mut counts: HashMap<String, (String, usize, bool)> = HashMap::new();
        for h in &hits {
            let ambiguous = table.known.get(&h.key).is_some_and(|(_, a)| *a);
            let e = counts
                .entry(h.key.clone())
                .or_insert_with(|| (h.display.clone(), 0, ambiguous));
            e.1 += 1;
            brand_ends.push((*src, h.end_raw.clone()));
        }
        for (key, (display, n, ambiguous)) in counts {
            let (score, reason) = match src {
                Src::Filename => (0.8, format!("“{display}” in the file name")),
                Src::Title => (0.75, format!("“{display}” in the PDF title/subject")),
                Src::Author => (0.7, format!("“{display}” as the PDF author")),
                Src::Text if ambiguous && key.len() > 3 => (
                    0.35,
                    format!("“{display}” on the first page (also a common word)"),
                ),
                Src::Text => (
                    0.5 + 0.1 * (n.min(4) - 1) as f64,
                    if n == 1 {
                        format!("“{display}” on the first page")
                    } else {
                        format!("“{display}” mentioned {n}× on the first page")
                    },
                ),
            };
            brands.add(&key, &display, score, *src, reason);
        }
    }
    let brand = finish(brands.best());

    // ---------------------------------------------------------------- model
    let mut models = Board::default();
    for (src, s) in &sources {
        let toks = tokens(s);
        let mut freq: HashMap<String, (String, usize)> = HashMap::new();
        for (i, t) in toks.iter().enumerate() {
            // After a label.
            let label = t.lower.trim_end_matches(['.', '#']);
            if MODEL_LABELS.contains(&label) {
                let mut j = i + 1;
                while j < toks.len()
                    && (toks[j].part
                        || LABEL_FILLERS.contains(&toks[j].lower.trim_end_matches(['.', '#'])))
                {
                    j += 1;
                }
                if let Some(next) = toks.get(j)
                    && let Some(key) = looks_like_model(&next.raw, true)
                {
                    models.add(
                        &key,
                        &next.raw,
                        0.85,
                        *src,
                        format!("after “{}” in {}", t.raw, src.place()),
                    );
                }
            }
            // A model written with spaces right after the brand: "Miele
            // G 7100 SC" → G7100SC (letters, digits, optional letters).
            if let Some((key, display)) = spaced_model(&toks, i)
                && i > 0
                && brand_ends
                    .iter()
                    .any(|(bs, end)| bs == src && toks[i - 1].raw.ends_with(end.as_str()))
            {
                let score = if *src == Src::Filename { 0.8 } else { 0.75 };
                models.add(
                    &key,
                    &display,
                    score,
                    *src,
                    format!("model number next to the brand in {}", src.place()),
                );
                continue;
            }
            let Some(key) = looks_like_model(&t.raw, false) else {
                continue;
            };
            // Right after a brand mention (within three tokens).
            let after_brand = (i.saturating_sub(3)..i).any(|k| {
                brand_ends
                    .iter()
                    .any(|(bs, end)| bs == src && toks[k].raw.ends_with(end.as_str()))
            });
            if after_brand {
                let score = if *src == Src::Filename { 0.8 } else { 0.75 };
                models.add(
                    &key,
                    &t.raw,
                    score,
                    *src,
                    format!("model-number shape next to the brand in {}", src.place()),
                );
                continue;
            }
            match src {
                Src::Filename => models.add(
                    &key,
                    &t.raw,
                    0.65,
                    *src,
                    "model-number shape in the file name".into(),
                ),
                Src::Title => models.add(
                    &key,
                    &t.raw,
                    0.6,
                    *src,
                    "model-number shape in the PDF title".into(),
                ),
                Src::Author => {}
                Src::Text => {
                    let e = freq.entry(key).or_insert_with(|| (t.raw.clone(), 0));
                    e.1 += 1;
                }
            }
        }
        for (key, (display, n)) in freq {
            if n >= 2 {
                models.add(
                    &key,
                    &display,
                    0.45,
                    *src,
                    format!("model-number shape repeated {n}× on the first page"),
                );
            }
        }
    }
    // On the cover (the first lines) and again later in the text: the
    // product's own name ("XJ6N"), unlike print and part numbers that only
    // appear on the cover ("DIC183", "B61-28199-G0").
    let cover_end = text
        .char_indices()
        .filter(|&(_, c)| c == '\n')
        .nth(COVER_LINES - 1)
        .map_or(text.len(), |(i, _)| i);
    let (cover, body) = text.split_at(cover_end);
    let mut seen_cover = std::collections::HashSet::new();
    for raw in cover.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let raw = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if !seen_cover.insert(raw) || !raw.chars().any(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let Some(key) = looks_like_model(raw, true) else {
            continue;
        };
        let n = word_occurrences(body, raw);
        if n > 0 {
            for _ in 0..n.min(5) {
                models.add(
                    &key,
                    raw,
                    0.9,
                    Src::Text,
                    "on the cover and again in the text".into(),
                );
            }
        }
    }
    let model = finish(models.best());

    // ---------------------------------------------------------- device type
    let mut types = Board::default();
    for (src, s) in &sources {
        if *src == Src::Author {
            continue;
        }
        let hay = haystack(s);
        for (label, keywords) in DEVICE_TYPES {
            let mut n = 0;
            let mut first = "";
            for kw in *keywords {
                let c = count_keyword(&hay, kw);
                if c > 0 && first.is_empty() {
                    first = kw;
                }
                n += c;
            }
            if n == 0 {
                continue;
            }
            let score = match src {
                Src::Filename => 0.75,
                Src::Title => 0.7,
                _ => (0.45 + 0.08 * (n.min(5) - 1) as f64).min(0.75),
            };
            types.add(
                label,
                label,
                score,
                *src,
                format!("“{first}” in {}", src.place()),
            );
        }
    }
    let device_type = finish(types.best());

    // ------------------------------------------------------------ doc type
    let mut docs = Board::default();
    for (src, s) in &sources {
        if *src == Src::Author {
            continue;
        }
        let s: String = if *src == Src::Text {
            s.chars().take(DOC_TYPE_TEXT).collect()
        } else {
            (*s).to_owned()
        };
        let hay = haystack(&s);
        let mut found: Vec<(DocType, &str)> = Vec::new();
        for (ty, keywords) in DOC_TYPES {
            if let Some(kw) = keywords.iter().find(|kw| count_keyword(&hay, kw) > 0) {
                found.push((*ty, kw));
            }
        }
        if found.iter().any(|(t, _)| *t != DocType::Manual) {
            found.retain(|(t, _)| *t != DocType::Manual);
        }
        for (ty, kw) in found {
            let score = match src {
                Src::Filename => 0.8,
                Src::Title => 0.75,
                _ => 0.55,
            };
            docs.add(
                ty.as_str(),
                ty.as_str(),
                score,
                *src,
                format!("“{kw}” in {}", src.place()),
            );
        }
    }
    let doc_type = finish(docs.best());

    Suggestions {
        brand,
        model,
        device_type,
        doc_type,
    }
}

/// `" w1 w2 … "`: folded words for keyword matching.
fn haystack(s: &str) -> String {
    let mut out = String::from(" ");
    for w in words(s) {
        // "UserManual", "QuickStartGuide": the camelCase parts are words.
        let parts = camel_parts(&w.raw);
        if parts.len() > 1 {
            for p in parts {
                out.push_str(&fold(p).replace('.', ""));
                out.push(' ');
            }
            continue;
        }
        // "lave-vaisselle", "d'installation": words() keeps apostrophes;
        // fold() already dropped them.
        out.push_str(&w.folded.replace('.', ""));
        out.push(' ');
    }
    out
}

/// Splits a camelCase word at lower→upper changes ("UserManual" → "User",
/// "Manual"). All-caps and all-lowercase words stay whole.
fn camel_parts(word: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut prev_lower = false;
    for (i, c) in word.char_indices() {
        if c.is_uppercase() && prev_lower && i > start {
            parts.push(&word[start..i]);
            start = i;
        }
        prev_lower = c.is_lowercase();
    }
    parts.push(&word[start..]);
    parts
}

fn count_keyword(hay: &str, kw: &str) -> usize {
    let needle = if kw.len() >= 6 {
        format!(" {kw}")
    } else {
        format!(" {kw} ")
    };
    hay.matches(needle.as_str()).count()
}

fn strip_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=5).contains(&ext.len())
                && ext.chars().all(char::is_alphanumeric) =>
        {
            stem
        }
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_name(name: &str) -> Suggestions {
        suggest(&SuggestInput {
            filename: name,
            ..Default::default()
        })
    }

    #[test]
    fn bosch_filename() {
        let s = from_name("Bosch_SMV4HCX48E_manual_de.pdf");
        let brand = s.brand.unwrap();
        assert_eq!(
            (brand.value.as_str(), brand.key.as_str()),
            ("Bosch", "bosch")
        );
        assert_eq!(brand.source, "filename");
        assert!(brand.confidence >= 0.8, "{brand:?}");
        let model = s.model.unwrap();
        assert_eq!(
            (model.value.as_str(), model.key.as_str()),
            ("SMV4HCX48E", "SMV4HCX48E")
        );
        assert!(model.confidence >= 0.75, "{model:?}");
        assert_eq!(s.doc_type.unwrap().value, "manual");
        assert!(s.device_type.is_none());
    }

    #[test]
    fn filenames() {
        let s = from_name("siemens-wm14n2g1-gebrauchsanleitung.pdf");
        assert_eq!(s.brand.unwrap().value, "Siemens");
        assert_eq!(s.model.unwrap().key, "WM14N2G1");
        assert_eq!(s.doc_type.unwrap().value, "manual");

        let s = from_name("DeLonghi ECAM 22.110 Kurzanleitung.pdf");
        assert_eq!(s.brand.unwrap().key, "delonghi");
        assert_eq!(s.doc_type.unwrap().value, "quick_guide");

        let s = from_name("Miele_G7100SC_Service_Manual.pdf");
        assert_eq!(s.model.unwrap().key, "G7100SC");
        assert_eq!(s.doc_type.unwrap().value, "service_manual");

        // Camera names: "123456.jpg" is not a model.
        let s = from_name("IMG_123456.jpg.pdf");
        assert!(s.model.is_none(), "{s:?}");
        let s = from_name("Bosch_photo_4711.png.pdf");
        assert!(s.model.is_none(), "{s:?}");

        // camelCase words are split for keywords.
        let s = from_name("BoschDishwasherUserManual.pdf");
        assert_eq!(s.doc_type.unwrap().value, "manual");
        let s = from_name("QuickStartGuide.pdf");
        assert_eq!(s.doc_type.unwrap().value, "quick_guide");

        // A spaced model right after the brand.
        let s = from_name("Miele G 7100 SC Gebrauchsanweisung.pdf");
        let model = s.model.unwrap();
        assert_eq!(model.key, "G7100SC", "{model:?}");
        assert_eq!(model.value, "G 7100 SC");
        let s = from_name("Miele WM 1400.pdf");
        assert_eq!(s.model.unwrap().key, "WM1400");
        // Not without a brand in front.
        let s = from_name("Seite G 7100 SC.pdf");
        assert!(s.model.is_none(), "{s:?}");

        let s = from_name("scan_20240301_0001.jpg");
        assert!(s.brand.is_none() && s.model.is_none(), "{s:?}");

        let s = from_name("Rechnung MediaMarkt 2024.pdf");
        assert_eq!(s.doc_type.unwrap().value, "receipt");
    }

    #[test]
    fn cover_model_repeated_in_the_text_wins_over_print_codes() {
        // A Yamaha manual: print and part codes on the cover, the model on
        // the cover and in the text, an unrelated "Type" label on page 2.
        let text = "DIC183\nXJ6N\nXJ6NA\nBEDIENUNGSANLEITUNG\nB61-28199-G0\n\
                    Bitte lesen Sie diese Bedienungsanleitung sorgfältig \ndurch.\n[German (G)]\n\n\
                    DECLARATION of CONFORMITY\nCompany: YAMAHA MOTOR ELECTRONICS CO., LTD.\n\
                    Type: 5SL-00\n\nVORWORT\nWillkommen in der Motorradwelt von Yamaha!\n\
                    Sie besitzen nun eine XJ6N/XJ6NA, die mit neuester Yamaha-Technologie \
                    entwickelt wurde. Damit Sie alle Vorzüge dieser XJ6N/XJ6NA nutzen können";
        let s = suggest(&SuggestInput {
            filename: "pb6128199g0g.pdf",
            metadata: vec![("Title", "")],
            text,
            extra_brands: vec![],
        });
        assert_eq!(s.model.as_ref().unwrap().value, "XJ6N", "{:?}", s.model);
        assert_eq!(s.brand.unwrap().value, "Yamaha");
        assert_eq!(word_occurrences("a XJ6N/XJ6NA XJ6NB", "XJ6N"), 1);
    }

    #[test]
    fn series_placeholders_are_no_model() {
        let text = "Register\nyour\nproduct\nonline\nde\nWaschmaschine\nWM..N...\n\
                    Ihre neue Waschmaschine\nSie haben sich für eine Waschmaschine der Marke \
                    Siemens entschieden. Modell: WM..N...";
        let s = suggest(&SuggestInput {
            filename: "9001322947_A.pdf",
            metadata: vec![("Title", "untitled")],
            text,
            extra_brands: vec![],
        });
        assert!(s.model.is_none(), "{:?}", s.model);
        assert_eq!(s.brand.unwrap().value, "Siemens");
    }

    #[test]
    fn model_shapes() {
        for ok in [
            "SMV4HCX48E",
            "SMV4HCX48E/01",
            "WM14N2G1",
            "KG39EAICA",
            "HD9252/90",
            "TE651209RW",
            "ECAM22.110",
        ] {
            assert!(looks_like_model(ok, false).is_some(), "{ok}");
        }
        for bad in [
            "230V",
            "1200W",
            "60cm",
            "50Hz",
            "60x60",
            "EN60335",
            "ISO9001",
            "IP44",
            "2024",
            "01.03.2024",
            "2024-03-01",
            "V1.2.3",
            "D-81739",
            "E15",
            "manual",
            "USB3",
            "Seite12",
            "0800123456789",
            "1,5",
            "Fehler",
            "123456.jpg",
            "4711.PNG",
            "WM..N...",
            "WM14..",
            "KG39-xxx",
        ] {
            assert!(looks_like_model(bad, false).is_none(), "{bad}");
        }
        assert_eq!(looks_like_model("7100", true).as_deref(), Some("7100"));
        // Not even after a label: too short, no digit, or a placeholder.
        assert!(looks_like_model("WM..N...", true).is_none());
        assert!(looks_like_model("WM", true).is_none());
    }

    #[test]
    fn text_and_metadata() {
        let s = suggest(&SuggestInput {
            filename: "download.pdf",
            metadata: vec![
                ("Title", "Gebrauchsanleitung Geschirrspüler"),
                ("Producer", "Bosch PDF Lib"),
            ],
            text: "BOSCH\nGebrauchsanleitung\nGeschirrspüler\nSMV4HCX48E\nRegister your product: E-Nr. SMV4HCX48E/01\n\
                   Robert Bosch Hausgeräte GmbH, Carl-Wery-Str. 34, D-81739 München. 230V 50Hz",
            extra_brands: vec![],
        });
        let brand = s.brand.unwrap();
        assert_eq!(brand.key, "bosch");
        assert_eq!(brand.source, "text");
        let model = s.model.unwrap();
        assert_eq!(model.key, "SMV4HCX48E");
        assert!(model.confidence >= 0.85, "{model:?}");
        let ty = s.device_type.unwrap();
        assert_eq!(ty.value, "Dishwasher");
        assert_eq!(ty.source, "pdf_metadata");
        assert!(ty.confidence > 0.7);
        assert_eq!(s.doc_type.unwrap().value, "manual");
    }

    #[test]
    fn labels_and_languages() {
        let s = suggest(&SuggestInput {
            filename: "doc1.pdf",
            text: "Notice d'utilisation\nLave-vaisselle\nModèle : ESF 5206 LOW\nType: F78420VI1P",
            ..Default::default()
        });
        assert_eq!(s.device_type.unwrap().value, "Dishwasher");
        assert_eq!(s.doc_type.unwrap().value, "manual");
        assert_eq!(s.model.unwrap().key, "F78420VI1P");

        let s = suggest(&SuggestInput {
            filename: "x.pdf",
            text: "Kühl-Gefrier-Kombination\nModell: KGN39VLEB\nMontageanleitung",
            ..Default::default()
        });
        assert_eq!(s.device_type.unwrap().value, "Fridge freezer");
        assert_eq!(s.model.unwrap().key, "KGN39VLEB");
        assert_eq!(s.doc_type.unwrap().value, "installation");
    }

    #[test]
    fn ambiguous_brands_need_capitals_in_text() {
        let s = suggest(&SuggestInput {
            filename: "x.pdf",
            text: "Use a sharp knife. The hp rating is 2. Die Farbe ist braun.",
            ..Default::default()
        });
        assert!(s.brand.is_none(), "{s:?}");
        let s = suggest(&SuggestInput {
            filename: "x.pdf",
            text: "LG Electronics. Washing machine F4WV709P1E.",
            ..Default::default()
        });
        assert_eq!(s.brand.unwrap().key, "lg");
        assert_eq!(s.model.unwrap().key, "F4WV709P1E");
    }

    #[test]
    fn household_brands_count() {
        let s = suggest(&SuggestInput {
            filename: "Zehnder_ComfoAir_Q350.pdf",
            extra_brands: vec!["Zehnder"],
            ..Default::default()
        });
        assert_eq!(s.brand.unwrap().value, "Zehnder");
        assert_eq!(s.model.unwrap().key, "Q350");
    }
}
