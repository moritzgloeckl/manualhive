//! Which AI figure text an editor should check most carefully:
//! a description sentence, a label or a legend entry that may
//! tell a reader what to do (or not to do). This classifier is
//! **no visibility rule**: readers see no AI-written figure text at all
//! until an editor approves it (`manualhive_db::ai_figures::READER_TEXT_SQL`).
//! What [`split`] would hold is stored as the figure's `risky` items
//! ([`manualhive_db::ai_figures::Figure::risky`]) and only orders the
//! review queue: those figures come first, marked "Check carefully". A
//! word-level check cannot guarantee that "do not" stayed where the page
//! put it, nor which object an instruction acts on, which is why approval,
//! not this list, decides what readers see.
//!
//! **Hold by default**. A description sentence goes unflagged only if
//! it opens descriptively: after [`LEADING`] adverbs (`only`, `also`,
//! `then`, `nur`, `seulement`, `solo`, `alleen`, …) its first word is one
//! of the [`OPENERS`] (articles and determiners, pronouns and
//! demonstratives that do not address the reader, numbers, prepositions,
//! and picture nouns such as `diagram`, `photo`, `icon`, `symbol`,
//! `labelled`, `close-up`, `Abbildung`, `schéma`, `primo piano`, `afbeelding`,
//! in EN/DE/FR/IT/NL) or a number. A legend meaning may also open with any
//! other word that is no instruction verb and is not followed by one of the
//! [`OBJECTS`] (`Frost protection`, `Door open`, `Kindersicherung aktiv`,
//! but not `Submerge the motor`, `Plonger la base`, `Keep away`).
//! Everything else is held: `Control panel with four buttons.` waits too
//! (accepted cost).
//!
//! **Held wherever they stand**, even after a descriptive opener (word
//! lists in their written form, compared [`fold`]ed: lower-case, without
//! accents):
//! * **negations**: every word [`negation`] knows (EN `not`, `never`,
//!   `no`, `cannot`, `n't` and `dont`, `cant`, `isnt`, …; DE `nicht`,
//!   `nie`, `niemals`, `kein…`; FR `ne`/`n'`, `pas`, `jamais`, `aucun(e)`;
//!   IT `non`, `mai`, `nessun…`; NL `niet`, `nooit`, `geen`) and
//!   [`MORE_NEGATIONS`] (`nothing`, `none`, `nichts`, `rien`, `niente`,
//!   `niets`, …);
//! * **obligations and permissions** ([`MODALS`]: `must`, `should`, `can`,
//!   `may`, `muss`, `darf`, `kann`, `doit`, `peut`, `faut`, `deve`, `può`,
//!   `moet`, `kan`, `mag`, …; [`MODAL_PAIRS`]: `need to`, `have to`, `top
//!   up`, `let op`);
//! * **prohibitions and warnings** ([`PROHIBITIONS`]: `prohibited`,
//!   `allowed`, `avoid`, `warning`, `verboten`, `erlaubt`, `Achtung`,
//!   `interdit`, `attention`, `vietato`, `pericolo`, `verboden`, `gevaar`,
//!   …);
//! * **instruction verbs** ([`EN_VERBS`], [`DE_VERBS`], [`NL_IMPERATIVES`],
//!   [`NL_VERBS`], [`FR_VERBS`], [`IT_VERBS`]): EN and NL imperatives first
//!   in a clause (after [`LEADING`] adverbs) or after an infinitive or
//!   modal marker (`to`, `must`, `te`, …): `Press START`, `Turn left to
//!   open`, `Druk op START`, but not the state `Door open` nor the noun
//!   compounds in [`COMPOUNDS`] (`Drain pump`, `Rinse aid`); DE infinitives
//!   and Sie-imperatives first or last in a clause, before `Sie` or after
//!   `zu` (`Öffnen Sie die Tür`, `Tür öffnen`, `Taste drücken`), also with
//!   a separable prefix (`einschalten`, `fernhalten`); NL infinitives last
//!   in a clause or after `te` (`Deur openen`); FR and IT infinitives and
//!   imperatives anywhere (`Ouvrir la porte`, `Appuyez sur`, `Aprire lo
//!   sportello`, `Premere`), as they are rarely anything else;
//! * in German text, a lower-case word in `-en`/`-eln`/`-ern` at the end
//!   of a clause, as an infinitive instruction ([`has_de_infinitive`]:
//!   `Gerät in Wasser tauchen`; nouns are capitalised, participles in
//!   `ge…` and [`DE_NOT_INFINITIVES`] such as `offen` are not counted).
//!
//! A label keeps a narrower rule: it is held for a negation, or for an
//! instruction when it has more than one word (`Press START`, `Do not
//! touch`): a single word on a button (`Open`, `START`) names it rather
//! than telling anyone to act.

use std::collections::HashSet;
use std::sync::LazyLock;

use manualhive_db::ai_figures::{FigureContent, LegendEntry};

use super::grounding::{clauses, fold, negation, sentences};

/// Negation words on top of [`negation`]'s.
pub const MORE_NEGATIONS: &[&str] = &[
    "nothing", "none", "nobody", "neither", "nor", "nichts", "niemand", "weder", "rien", "niente",
    "nulla", "niets", "niemand", "nergens",
];

/// Words of obligation and permission (EN/DE/FR/IT/NL), anywhere.
#[rustfmt::skip]
pub const MODALS: &[&str] = &[
    // English
    "must", "should", "shall", "can", "could", "may", "might", "ought",
    // German
    "muss", "müssen", "musst", "müsst", "sollte", "sollten", "soll", "sollen", "darf", "dürfen",
    "kann", "können", "könnte", "könnten", "mag", "mögen",
    // French
    "doit", "doivent", "devez", "devrait", "devraient", "faut", "peut", "peuvent", "pouvez",
    "pourrait",
    // Italian
    "deve", "devono", "devi", "dovete", "dovrebbe", "bisogna", "occorre", "può", "possono", "puoi",
    "potete",
    // Dutch
    "moet", "moeten", "mag", "mogen", "kan", "kunnen", "kunt", "dient", "dienen", "hoeft", "hoeven",
];

/// Two-word obligations and instructions (`need to`, `have to`, `top
/// up`, NL `let op`, `pas op`), anywhere.
pub const MODAL_PAIRS: &[(&str, &str)] = &[
    ("top", "up"),
    ("need", "to"),
    ("needs", "to"),
    ("have", "to"),
    ("has", "to"),
    ("let", "op"),
    ("pas", "op"),
];

/// Words of prohibition, permission and warning (EN/DE/FR/IT/NL),
/// anywhere.
#[rustfmt::skip]
pub const PROHIBITIONS: &[&str] = &[
    // English
    "prohibited", "forbidden", "allowed", "permitted", "avoid", "warning", "caution", "danger",
    "prohibits", "allows", "permits",
    // German
    "verboten", "untersagt", "erlaubt", "zulässig", "unzulässig", "achtung", "vorsicht", "warnung",
    "gefahr",
    // French
    "interdit", "interdite", "interdits", "interdites", "autorisé", "autorisée", "autorisés",
    "attention", "danger", "avertissement",
    // Italian
    "vietato", "vietata", "vietati", "vietate", "proibito", "consentito", "consentita",
    "consentiti", "attenzione", "pericolo", "avvertenza",
    // Dutch
    "verboden", "toegestaan", "waarschuwing", "gevaar", "opgelet",
];

/// Words a description sentence may open with to go unflagged (after
/// [`LEADING`] adverbs; numbers too): articles and determiners, pronouns
/// and demonstratives that do not address the reader, prepositions, and
/// nouns that name a picture (EN/DE/FR/IT/NL). `you`/`Sie`/`u` are not
/// here: such sentences address the reader.
#[rustfmt::skip]
pub const OPENERS: &[&str] = &[
    // English
    "a", "an", "the", "this", "these", "that", "those", "it", "its", "there", "here", "they",
    "their", "each", "every", "both", "all", "some", "several", "many", "most", "one", "two",
    "three", "four", "five", "six", "seven", "eight", "nine", "ten", "twelve", "in", "on", "at",
    "of", "with", "above", "below", "under", "underneath", "beneath", "behind", "beside", "next",
    "near", "inside", "outside", "along", "around", "between", "from", "across", "closeup",
    "diagram", "photo", "photograph", "picture", "image", "illustration", "drawing", "sketch",
    "icon", "icons", "symbol", "symbols", "label", "labels", "labelled", "labeled", "view",
    "exploded", "cross", "schematic", "overview", "detail", "figure", "graphic", "pictogram",
    "pictograms", "logo", "arrow", "arrows", "chart", "table", "front", "rear", "side", "top",
    "bottom", "left", "right",
    // German
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "eines",
    "dieser", "diese", "dieses", "diesem", "diesen", "es", "er", "hier", "dort", "zwei", "drei",
    "vier", "fünf", "sechs", "sieben", "acht", "neun", "zehn", "alle", "jede", "jeder", "jedes",
    "beide", "mehrere", "im", "am", "auf", "unter", "über", "neben", "hinter", "mit", "zwischen",
    "links", "rechts", "oben", "unten", "abbildung", "diagramm", "foto", "bild", "symbol",
    "symbole", "nahaufnahme", "detailansicht", "ansicht", "schema", "zeichnung", "darstellung",
    "piktogramm", "piktogramme", "explosionszeichnung", "skizze", "grafik", "übersicht",
    "beschriftung", "beschriftet", "querschnitt",
    // French
    "le", "la", "les", "l", "un", "une", "des", "du", "ce", "cet", "cette", "ces", "il", "elle",
    "ils", "elles", "c", "voici", "deux", "trois", "quatre", "cinq", "sept", "huit", "neuf", "dix",
    "chaque", "tous", "toutes", "plusieurs", "au", "aux", "dans", "sur", "sous", "derrière",
    "devant", "avec", "entre", "près", "schéma", "diagramme", "image", "dessin", "vue", "symbole",
    "symboles", "icône", "pictogramme", "étiquette", "légende", "détail", "aperçu",
    // Italian
    "lo", "i", "gli", "uno", "questo", "questa", "questi", "queste", "quel", "quello", "quella",
    "ecco", "due", "tre", "quattro", "cinque", "sei", "sette", "otto", "nove", "dieci", "ogni",
    "tutti", "tutte", "diversi", "alcuni", "nel", "nella", "nei", "nelle", "sul", "sulla", "sui",
    "sotto", "sopra", "dietro", "accanto", "con", "tra", "fra", "al", "alla", "del", "della",
    "schema", "diagramma", "immagine", "illustrazione", "disegno", "vista", "simbolo", "simboli",
    "icona", "icone", "etichetta", "dettaglio", "panoramica",
    // Dutch
    "de", "het", "een", "dit", "deze", "dat", "die", "er", "daar", "twee", "drie", "vier", "vijf",
    "zes", "zeven", "acht", "negen", "tien", "elke", "elk", "beide", "enkele", "op", "boven",
    "naast", "achter", "voor", "met", "tussen", "bij", "links", "rechts", "afbeelding",
    "illustratie", "tekening", "symbool", "symbolen", "icoon", "overzicht", "aanzicht", "doorsnede",
];

/// Two-word openers (`gros plan`, `primo piano`: close-up).
pub const OPENER_PAIRS: &[(&str, &str)] = &[("gros", "plan"), ("primo", "piano"), ("close", "up")];

/// Words that, second in a legend meaning, show that the first word is a
/// verb acting on them (`Submerge the motor`, `Plonger la base`, `Dompel
/// de voet`, `Keep away`): articles, demonstratives, possessives and
/// object pronouns.
#[rustfmt::skip]
pub const OBJECTS: &[&str] = &[
    "a", "an", "the", "this", "these", "that", "those", "it", "them", "your", "its", "away",
    "everything", "der", "die", "das", "den", "dem", "ein", "eine", "einen", "es", "ihr", "ihre",
    "ihren", "le", "la", "les", "l", "un", "une", "des", "du", "votre", "vos", "ce", "cette", "ces",
    "il", "lo", "gli", "uno", "questo", "questa", "de", "het", "een", "uw", "dit", "deze",
];

/// EN noun compounds whose first word is also a verb (`Drain pump`,
/// `Rinse aid`): not an instruction.
pub const COMPOUNDS: &[(&str, &str)] = &[
    ("drain", "pump"),
    ("drain", "hose"),
    ("drain", "valve"),
    ("drain", "filter"),
    ("drain", "outlet"),
    ("fill", "level"),
    ("fill", "line"),
    ("fill", "mark"),
    ("lock", "indicator"),
    ("lock", "symbol"),
    ("lock", "lever"),
    ("release", "button"),
    ("release", "lever"),
    ("push", "button"),
    ("start", "button"),
    ("stop", "button"),
    ("rinse", "aid"),
    ("wash", "arm"),
    ("spray", "arm"),
    ("wash", "programme"),
    ("wash", "program"),
    ("wash", "cycle"),
    ("rinse", "cycle"),
    ("dry", "cycle"),
    ("switch", "position"),
    ("hold", "button"),
    ("set", "button"),
    ("plug", "socket"),
];

/// Words that end in `-en` but are no DE infinitive (adverbs,
/// prepositions, adjectives, participles without `ge`).
#[rustfmt::skip]
pub const DE_NOT_INFINITIVES: &[&str] = &[
    "offen", "oben", "unten", "trocken", "innen", "aussen", "hinten", "eben", "wegen", "gegen",
    "zwischen", "neben", "morgen", "vorhanden", "unterbrochen", "verschlossen", "verborgen",
    "vollen", "einzelnen", "anderen", "beiden", "allen", "eigenen",
];

/// EN instruction verbs (base form): an instruction when first in a
/// clause or after an [`EN_MARKERS`] word.
pub const EN_VERBS: &[&str] = &[
    "open",
    "close",
    "shut",
    "press",
    "push",
    "pull",
    "turn",
    "twist",
    "rotate",
    "remove",
    "insert",
    "use",
    "touch",
    "unplug",
    "plug",
    "connect",
    "disconnect",
    "clean",
    "fill",
    "refill",
    "empty",
    "check",
    "replace",
    "switch",
    "lift",
    "hold",
    "release",
    "slide",
    "put",
    "place",
    "add",
    "pour",
    "wipe",
    "attach",
    "detach",
    "tighten",
    "loosen",
    "install",
    "mount",
    "adjust",
    "avoid",
    "ensure",
    "make",
    "wait",
    "do",
    "drain",
    "descale",
    "reset",
    "contact",
    "call",
    "wear",
    "cover",
    "leave",
    "let",
    "apply",
    "screw",
    "unscrew",
    "tilt",
    "shake",
    "move",
    "carry",
    "operate",
    "take",
    "fit",
    "keep",
    "submerge",
    "immerse",
    "dip",
    "wash",
    "rinse",
    "dry",
    "store",
    "set",
    "start",
    "stop",
    "allow",
    "select",
    "choose",
    "lower",
    "raise",
    "reach",
    "grasp",
    "unlock",
    "lock",
    "cut",
    "fold",
    "unfold",
    "hang",
    "lay",
    "bend",
    "lean",
    "soak",
    "spray",
    "dismantle",
    "disassemble",
    "assemble",
    "repair",
    "lubricate",
    "ventilate",
    "align",
    "fix",
    "secure",
    "protect",
    "inspect",
    "follow",
    "read",
    "observe",
    "remember",
    "be",
    "dispose",
    "recycle",
    "discard",
    "throw",
    "handle",
    "grip",
    "clamp",
    "fasten",
    "unfasten",
];

/// Words after which an EN or NL verb is an instruction (`to open`,
/// `must open`, `then press`, `om … te openen`).
pub const EN_MARKERS: &[&str] = &[
    "to", "must", "should", "please", "then", "always", "never", "first", "and", "or", "not", "te",
    "dan", "eerst", "altijd",
];

/// Adverbs that may stand before the verb at the start of a clause.
pub const LEADING: &[&str] = &[
    "please",
    "then",
    "first",
    "always",
    "now",
    "carefully",
    "gently",
    "firmly",
    "briefly",
    "again",
    "simply",
    "just",
    "finally",
    "next",
    "never",
    "do",
    "bitte",
    "dann",
    "zuerst",
    "immer",
    "vorsichtig",
    "jetzt",
    "nun",
    "erst",
    "dan",
    "eerst",
    "altijd",
    "nu",
    "voorzichtig",
    "only",
    "also",
    "nur",
    "auch",
    "seulement",
    "aussi",
    "uniquement",
    "solo",
    "anche",
    "soltanto",
    "alleen",
    "ook",
    "enkel",
    "still",
    "even",
];

/// DE instruction verbs (infinitive, which is also the Sie-imperative).
pub const DE_VERBS: &[&str] = &[
    "öffnen",
    "schließen",
    "schliessen",
    "drücken",
    "ziehen",
    "drehen",
    "entfernen",
    "einsetzen",
    "einlegen",
    "verwenden",
    "benutzen",
    "nutzen",
    "berühren",
    "reinigen",
    "säubern",
    "füllen",
    "befüllen",
    "leeren",
    "entleeren",
    "prüfen",
    "überprüfen",
    "kontrollieren",
    "ersetzen",
    "austauschen",
    "schalten",
    "stecken",
    "trennen",
    "lösen",
    "heben",
    "anheben",
    "gießen",
    "wischen",
    "spülen",
    "anschließen",
    "montieren",
    "befestigen",
    "festziehen",
    "warten",
    "vermeiden",
    "sicherstellen",
    "achten",
    "tragen",
    "abdecken",
    "entkalken",
    "zurücksetzen",
    "verriegeln",
    "entriegeln",
    "tippen",
    "wählen",
    "starten",
    "stoppen",
    "halten",
    "stellen",
    "legen",
    "setzen",
    "geben",
    "nehmen",
    "lassen",
    "schieben",
    "kippen",
    "schütteln",
    "tauchen",
    "waschen",
    "lagern",
    "bewahren",
    "trocknen",
    "kühlen",
    "schneiden",
    "bedienen",
    "betreiben",
    "betätigen",
    "greifen",
    "fassen",
    "verbinden",
    "einstellen",
    "aufstellen",
    "sperren",
    "beachten",
    "lesen",
    "folgen",
    "reparieren",
    "zerlegen",
    "abnehmen",
    "aufbewahren",
    "benetzen",
    "besprühen",
    "sprühen",
    "schütten",
    "einweichen",
    "hängen",
    "lehnen",
    "stützen",
    "erhitzen",
    "erwärmen",
    "entsorgen",
    "werfen",
    "sichern",
    "schützen",
    "schmieren",
    "ölen",
    "lüften",
    "abwarten",
];

/// Separable prefixes of DE verbs (`einschalten`, `herausziehen`).
const DE_PREFIXES: &[&str] = &[
    "", "ab", "an", "auf", "aus", "ein", "heraus", "hinein", "herunter", "nach", "zu", "zurück",
    "fest", "los", "weg", "durch", "um",
];

/// NL imperatives: an instruction first in a clause, as EN.
pub const NL_IMPERATIVES: &[&str] = &[
    "open",
    "sluit",
    "druk",
    "trek",
    "duw",
    "draai",
    "verwijder",
    "plaats",
    "gebruik",
    "raak",
    "ontkoppel",
    "haal",
    "reinig",
    "maak",
    "vul",
    "controleer",
    "vervang",
    "zet",
    "schakel",
    "houd",
    "laat",
    "giet",
    "voeg",
    "veeg",
    "spoel",
    "wacht",
    "vermijd",
    "steek",
    "til",
    "neem",
    "bel",
    "kies",
    "dompel",
    "was",
    "bewaar",
    "droog",
    "stel",
    "ontgrendel",
    "vergrendel",
    "berg",
    "snij",
    "kook",
    "verwarm",
    "laad",
    "volg",
    "lees",
    "let",
    "gooi",
    "zorg",
    "schroef",
    "bevestig",
    "demonteer",
    "monteer",
    "koppel",
    "hang",
    "dek",
    "spuit",
];

/// NL infinitives: an instruction first or last in a clause or after `te`
/// (`Deur openen`, `om de deur te openen`).
pub const NL_VERBS: &[&str] = &[
    "openen",
    "sluiten",
    "drukken",
    "trekken",
    "duwen",
    "draaien",
    "verwijderen",
    "plaatsen",
    "gebruiken",
    "aanraken",
    "ontkoppelen",
    "uittrekken",
    "reinigen",
    "schoonmaken",
    "vullen",
    "bijvullen",
    "legen",
    "ledigen",
    "controleren",
    "vervangen",
    "zetten",
    "inschakelen",
    "uitschakelen",
    "houden",
    "laten",
    "gieten",
    "toevoegen",
    "afvegen",
    "spoelen",
    "wachten",
    "vermijden",
    "insteken",
    "optillen",
    "tillen",
    "nemen",
    "bellen",
    "losmaken",
    "vastdraaien",
    "dichtdraaien",
    "ontkalken",
    "kiezen",
    "dompelen",
    "onderdompelen",
    "wassen",
    "bewaren",
    "opbergen",
    "drogen",
    "afdrogen",
    "instellen",
    "ontgrendelen",
    "vergrendelen",
    "leggen",
    "neerzetten",
    "wegzetten",
    "uitzetten",
    "aanzetten",
    "ophangen",
    "snijden",
    "koken",
    "verwarmen",
    "opladen",
    "volgen",
    "lezen",
    "weggooien",
    "schroeven",
    "bevestigen",
    "demonteren",
    "monteren",
    "aansluiten",
    "afdekken",
    "spuiten",
    "weghouden",
    "buitenhouden",
];

/// FR instruction verbs: infinitives and imperatives (not forms that are
/// also common nouns or adjectives: `touche`, `porte`, `place`, `vide`).
pub const FR_VERBS: &[&str] = &[
    "ouvrir",
    "ouvrez",
    "ouvre",
    "fermer",
    "fermez",
    "appuyer",
    "appuyez",
    "appuie",
    "tirer",
    "tirez",
    "pousser",
    "poussez",
    "tourner",
    "tournez",
    "retirer",
    "retirez",
    "enlever",
    "enlevez",
    "insérer",
    "insérez",
    "introduire",
    "introduisez",
    "utiliser",
    "utilisez",
    "toucher",
    "touchez",
    "débrancher",
    "débranchez",
    "brancher",
    "branchez",
    "nettoyer",
    "nettoyez",
    "remplir",
    "remplissez",
    "vider",
    "videz",
    "vérifier",
    "vérifiez",
    "contrôler",
    "contrôlez",
    "remplacer",
    "remplacez",
    "mettre",
    "mettez",
    "placer",
    "placez",
    "verser",
    "versez",
    "ajouter",
    "ajoutez",
    "essuyer",
    "essuyez",
    "rincer",
    "rincez",
    "laver",
    "lavez",
    "régler",
    "réglez",
    "maintenir",
    "maintenez",
    "relâcher",
    "relâchez",
    "attendre",
    "attendez",
    "éviter",
    "évitez",
    "sélectionner",
    "sélectionnez",
    "allumer",
    "allumez",
    "éteindre",
    "éteignez",
    "verrouiller",
    "verrouillez",
    "déverrouiller",
    "déverrouillez",
    "soulever",
    "soulevez",
    "presser",
    "pressez",
    "serrer",
    "serrez",
    "desserrer",
    "desserrez",
    "détartrer",
    "détartrez",
    "appeler",
    "appelez",
    "contacter",
    "contactez",
    "porter",
    "portez",
    "laisser",
    "laissez",
    "démarrer",
    "démarrez",
    "arrêter",
    "arrêtez",
    "plonger",
    "plongez",
    "immerger",
    "immergez",
    "conserver",
    "conservez",
    "couper",
    "coupez",
    "tenir",
    "tenez",
    "ranger",
    "rangez",
    "stocker",
    "stockez",
    "entreposer",
    "entreposez",
    "sécher",
    "séchez",
    "garder",
    "gardez",
    "éloigner",
    "éloignez",
    "poser",
    "posez",
    "installer",
    "installez",
    "raccorder",
    "raccordez",
    "connecter",
    "connectez",
    "déconnecter",
    "déconnectez",
    "choisir",
    "choisissez",
    "abaisser",
    "abaissez",
    "levez",
    "saisir",
    "saisissez",
    "démonter",
    "démontez",
    "monter",
    "montez",
    "réparer",
    "réparez",
    "chauffer",
    "chauffez",
    "refroidir",
    "suivre",
    "suivez",
    "lire",
    "lisez",
    "jeter",
    "jetez",
    "fixer",
    "fixez",
    "protéger",
    "protégez",
    "graisser",
    "lubrifier",
    "aérer",
    "aérez",
    "pulvériser",
    "vaporiser",
    "tremper",
    "trempez",
    "faites",
    "veiller",
    "veillez",
    "assurez",
    "assurer",
    "mouiller",
    "mouillez",
    "exposer",
    "exposez",
    "pencher",
    "penchez",
    "retourner",
    "retournez",
    "sortir",
    "sortez",
];

/// IT instruction verbs: infinitives and imperatives (not `ruota`
/// "wheel", `regolare` "regular").
pub const IT_VERBS: &[&str] = &[
    "aprire",
    "apra",
    "apri",
    "aprite",
    "chiudere",
    "chiuda",
    "chiudi",
    "premere",
    "prema",
    "premi",
    "tirare",
    "tiri",
    "tira",
    "spingere",
    "spinga",
    "spingi",
    "girare",
    "giri",
    "gira",
    "ruotare",
    "ruoti",
    "rimuovere",
    "rimuova",
    "rimuovi",
    "togliere",
    "tolga",
    "togli",
    "inserire",
    "inserisca",
    "inserisci",
    "usare",
    "usi",
    "utilizzare",
    "utilizzi",
    "utilizza",
    "toccare",
    "tocchi",
    "tocca",
    "staccare",
    "stacchi",
    "stacca",
    "scollegare",
    "scolleghi",
    "collegare",
    "colleghi",
    "pulire",
    "pulisca",
    "pulisci",
    "riempire",
    "riempia",
    "riempi",
    "svuotare",
    "svuoti",
    "svuota",
    "controllare",
    "controlli",
    "controlla",
    "verificare",
    "verifichi",
    "sostituire",
    "sostituisca",
    "sostituisci",
    "mettere",
    "metta",
    "metti",
    "versare",
    "versi",
    "aggiungere",
    "aggiunga",
    "aggiungi",
    "sciacquare",
    "sciacqui",
    "attendere",
    "attenda",
    "evitare",
    "eviti",
    "accendere",
    "accenda",
    "spegnere",
    "spenga",
    "sbloccare",
    "sblocchi",
    "bloccare",
    "blocchi",
    "sollevare",
    "sollevi",
    "chiamare",
    "chiami",
    "contattare",
    "contatti",
    "indossare",
    "indossi",
    "lasciare",
    "lasci",
    "lavare",
    "lavi",
    "asciugare",
    "asciughi",
    "avviare",
    "avvii",
    "selezionare",
    "selezioni",
    "immergere",
    "immerga",
    "immergi",
    "tenere",
    "tenga",
    "tieni",
    "conservare",
    "conservi",
    "riporre",
    "riponga",
    "tagliare",
    "mantenere",
    "mantenga",
    "collocare",
    "collochi",
    "posizionare",
    "installare",
    "installi",
    "scegliere",
    "scelga",
    "abbassare",
    "abbassi",
    "alzare",
    "alzi",
    "afferrare",
    "afferri",
    "aspettare",
    "aspetti",
    "impostare",
    "imposti",
    "montare",
    "monti",
    "smontare",
    "smonti",
    "riparare",
    "ripari",
    "riscaldare",
    "raffreddare",
    "seguire",
    "segua",
    "leggere",
    "legga",
    "gettare",
    "getti",
    "fissare",
    "fissi",
    "proteggere",
    "protegga",
    "lubrificare",
    "spruzzare",
    "bagnare",
    "bagni",
    "esporre",
    "esponga",
    "appoggiare",
    "appoggi",
    "assicurarsi",
    "assicurare",
    "porre",
    "ponga",
    "agganciare",
    "sganciare",
    "estrarre",
    "estragga",
    "capovolgere",
    "inclinare",
];

fn folded(list: &[&str]) -> HashSet<String> {
    list.iter().map(|w| fold(w)).collect()
}

fn folded_pairs(list: &[(&str, &str)]) -> HashSet<(String, String)> {
    list.iter().map(|(a, b)| (fold(a), fold(b))).collect()
}

static NEGATIONS: LazyLock<HashSet<String>> = LazyLock::new(|| folded(MORE_NEGATIONS));
static MODAL: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut s = folded(MODALS);
    s.extend(folded(PROHIBITIONS));
    s
});
static PAIRS: LazyLock<HashSet<(String, String)>> = LazyLock::new(|| folded_pairs(MODAL_PAIRS));
static EN: LazyLock<HashSet<String>> = LazyLock::new(|| folded(EN_VERBS));
static NL: LazyLock<HashSet<String>> = LazyLock::new(|| folded(NL_IMPERATIVES));
static NL_INF: LazyLock<HashSet<String>> = LazyLock::new(|| folded(NL_VERBS));
static ROMANCE: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut s = folded(FR_VERBS);
    s.extend(folded(IT_VERBS));
    s
});
static DE: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut s = HashSet::new();
    for v in DE_VERBS {
        for p in DE_PREFIXES {
            s.insert(fold(&format!("{p}{v}")));
        }
    }
    s
});
static MARKERS: LazyLock<HashSet<String>> = LazyLock::new(|| folded(EN_MARKERS));
static LEAD: LazyLock<HashSet<String>> = LazyLock::new(|| folded(LEADING));
static OPEN: LazyLock<HashSet<String>> = LazyLock::new(|| folded(OPENERS));
static OPEN_PAIRS: LazyLock<HashSet<(String, String)>> =
    LazyLock::new(|| folded_pairs(OPENER_PAIRS));
static OBJECT: LazyLock<HashSet<String>> = LazyLock::new(|| folded(OBJECTS));
static COMPOUND: LazyLock<HashSet<(String, String)>> = LazyLock::new(|| folded_pairs(COMPOUNDS));
static NOT_INF: LazyLock<HashSet<String>> = LazyLock::new(|| folded(DE_NOT_INFINITIVES));

/// `text` with a hyphenated `non-` joined to its word (`non-stick` is
/// not a negation) and `close-up` written `closeup` (a picture, not
/// `close`).
fn prepared(text: &str) -> String {
    let cs: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let at = |i: usize, word: &str| {
        cs.len() > i + word.len()
            && cs[i..i + word.len()]
                .iter()
                .zip(word.chars())
                .all(|(a, b)| a.to_lowercase().eq(std::iter::once(b)))
            && super::grounding::is_minus(cs[i + word.len()])
    };
    while i < cs.len() {
        let at_word = i == 0 || !cs[i - 1].is_alphanumeric();
        if at_word && at(i, "non") && cs.get(i + 4).is_some_and(|c| c.is_alphabetic()) {
            out.extend(&cs[i..i + 3]);
            i += 4;
            continue;
        }
        if at_word && at(i, "close") && cs.get(i + 6).is_some_and(|c| matches!(c, 'u' | 'U')) {
            out.extend(&cs[i..i + 5]);
            i += 6;
            continue;
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

/// Whether `text` has a negation.
pub fn has_negation(text: &str) -> bool {
    clauses(&prepared(text))
        .iter()
        .flatten()
        .any(|w| negation(w) != 0 || NEGATIONS.contains(w))
}

/// Whether `text` has a word of obligation, permission, prohibition or
/// warning ([`MODALS`], [`MODAL_PAIRS`], [`PROHIBITIONS`]).
pub fn has_modal(text: &str) -> bool {
    clauses(&prepared(text)).iter().any(|clause| {
        clause.iter().any(|w| MODAL.contains(w))
            || clause
                .windows(2)
                .any(|p| PAIRS.contains(&(p[0].clone(), p[1].clone())))
    })
}

/// Whether `w`, followed by `next`, is an EN noun compound
/// ([`COMPOUNDS`]).
fn compound(w: &str, next: Option<&String>) -> bool {
    next.is_some_and(|n| COMPOUND.contains(&(w.to_owned(), n.clone())))
}

/// Whether the folded word `w` is in any instruction verb list (EN, DE,
/// FR, IT, NL).
pub fn is_instruction_verb(w: &str) -> bool {
    any_verb(w)
}

/// Whether `w` is in any instruction verb list.
fn any_verb(w: &str) -> bool {
    EN.contains(w) || NL.contains(w) || NL_INF.contains(w) || DE.contains(w) || ROMANCE.contains(w)
}

/// Whether `text` has an instruction verb (see the module docs).
pub fn has_instruction(text: &str) -> bool {
    for clause in clauses(&prepared(text)) {
        let first = clause
            .iter()
            .position(|w| !LEAD.contains(w))
            .unwrap_or(clause.len());
        let last = clause.len().checked_sub(1);
        for (i, w) in clause.iter().enumerate() {
            if ROMANCE.contains(w) {
                return true;
            }
            let prev = i.checked_sub(1).map(|p| clause[p].as_str());
            let marked = prev.is_some_and(|p| MARKERS.contains(p));
            if (EN.contains(w) || NL.contains(w) || NL_INF.contains(w))
                && (i == first || marked)
                && !compound(w, clause.get(i + 1))
            {
                return true;
            }
            if NL_INF.contains(w) && Some(i) == last {
                return true;
            }
            if DE.contains(w)
                && (i == first
                    || Some(i) == last
                    || prev == Some("zu")
                    || clause.get(i + 1).is_some_and(|n| n == "sie"))
            {
                return true;
            }
        }
    }
    false
}

/// Whether German `text` ends a clause with a lower-case word in `-en`,
/// `-eln` or `-ern` that is not a participle (`ge…`, `abge…`) or one of
/// [`DE_NOT_INFINITIVES`]: an infinitive instruction (`Gerät in Wasser
/// tauchen`, `Von Kindern fernhalten`). Nouns are capitalised in German.
pub fn has_de_infinitive(text: &str) -> bool {
    text.split(|c: char| {
        matches!(
            c,
            ',' | ';' | ':' | '.' | '!' | '?' | '\u{2026}' | '(' | ')'
        ) || super::grounding::is_minus(c)
    })
    .filter_map(|part| part.split_whitespace().last())
    .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()))
    .any(|w| {
        let f = fold(w);
        let participle = DE_PREFIXES
            .iter()
            .any(|p| f.strip_prefix(p).is_some_and(|r| r.starts_with("ge")));
        w.chars().next().is_some_and(char::is_lowercase)
            && f.chars().count() >= 5
            && (f.ends_with("en") || f.ends_with("eln") || f.ends_with("ern"))
            && !participle
            && !NOT_INF.contains(&f)
    })
}

/// Whether `text` opens descriptively (see the module docs): after
/// [`LEADING`] adverbs, with one of the [`OPENERS`] or [`OPENER_PAIRS`] or
/// a number; for a legend meaning (`legend`) also with any word that is
/// no instruction verb and is not followed by one of the [`OBJECTS`]
/// (`Frost protection`, `Door open`, but not `Submerge the motor`).
pub fn opens_descriptively(text: &str, legend: bool) -> bool {
    let cls = clauses(&prepared(text));
    let Some((clause, i)) = cls
        .iter()
        .find_map(|c| Some((c, c.iter().position(|w| !LEAD.contains(w))?)))
    else {
        return false;
    };
    let w = &clause[i];
    let next = clause.get(i + 1);
    if OPEN.contains(w)
        || w.chars().any(|c| c.is_ascii_digit())
        || next.is_some_and(|n| OPEN_PAIRS.contains(&(w.clone(), n.clone())))
    {
        return true;
    }
    legend && (!any_verb(w) || compound(w, next)) && next.is_none_or(|n| !OBJECT.contains(n))
}

/// Whether a German text (`lang`) is meant.
fn german(lang: &str) -> bool {
    lang.to_ascii_lowercase().starts_with("de")
}

/// Whether text has a negation, a modal, a prohibition or an instruction
/// anywhere.
fn flagged(text: &str, lang: &str) -> bool {
    has_negation(text)
        || has_modal(text)
        || has_instruction(text)
        || german(lang) && has_de_infinitive(text)
}

/// Whether a description sentence (written in `lang`) must wait for an
/// editor: it does not open descriptively, or it has a negation, a modal,
/// a prohibition or an instruction anywhere.
pub fn needs_review(sentence: &str, lang: &str) -> bool {
    flagged(sentence, lang) || !opens_descriptively(sentence, false)
}

/// Whether a legend meaning must wait for an editor: as
/// [`needs_review`], but it may also open with a noun.
pub fn meaning_needs_review(meaning: &str, lang: &str) -> bool {
    flagged(meaning, lang) || !opens_descriptively(meaning, true)
}

/// Whether a label must wait for an editor: a negation, or an instruction
/// of more than one word.
pub fn label_needs_review(label: &str) -> bool {
    has_negation(label) || fold(label).split(' ').count() > 1 && has_instruction(label)
}

/// `content` (written in `lang`) split into the unflagged items and those
/// an editor should check most carefully (stored as `risky`; ordering only).
pub fn split(content: FigureContent, lang: &str) -> (FigureContent, FigureContent) {
    let mut shown = FigureContent::default();
    let mut held = FigureContent::default();
    let mut keep = Vec::new();
    let mut hold = Vec::new();
    for s in sentences(&content.description) {
        let s = s.trim();
        if s.is_empty() {
            continue;
        }
        if needs_review(s, lang) {
            hold.push(s);
        } else {
            keep.push(s);
        }
    }
    shown.description = keep.join(" ");
    held.description = hold.join(" ");
    for l in content.labels {
        if label_needs_review(&l) {
            held.labels.push(l);
        } else {
            shown.labels.push(l);
        }
    }
    for e in content.legend {
        let LegendEntry { symbol, meaning } = &e;
        if meaning_needs_review(meaning, lang) || label_needs_review(symbol) {
            held.legend.push(e);
        } else {
            shown.legend.push(e);
        }
    }
    (shown, held)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Instructions, prohibitions and permissions in five languages (with
    /// every example): held as description sentences and as legend
    /// meanings alike.
    const INSTRUCTIONS: &[(&str, &str)] = &[
        // English
        ("en", "Do not open the door"),
        ("en", "Don't open the door during the spin cycle."),
        ("en", "Dont open the door."),
        ("en", "You cant open the door while it is hot."),
        ("en", "The door isnt locked."),
        ("en", "The lid wont open during the cycle."),
        ("en", "Never use the oven without the tray."),
        ("en", "The door cannot be opened."),
        ("en", "Press START"),
        ("en", "Turn left to open."),
        ("en", "Remove the filter and clean it."),
        ("en", "Then press the button."),
        ("en", "The door must stay closed."),
        ("en", "No detergent needed."),
        ("en", "Keep the lid open while blending."),
        ("en", "Submerge the motor unit in water."),
        ("en", "Wash the filter in the dishwasher."),
        ("en", "Store the appliance outdoors."),
        ("en", "Set the temperature to maximum."),
        ("en", "Allow the appliance to cool"),
        ("en", "Keep away from children."),
        ("en", "Only use hot water."),
        ("en", "Also remove the filter."),
        ("en", "Just rinse the jug under the tap."),
        ("en", "The door can be opened during the cycle."),
        ("en", "You may open the door at any time."),
        ("en", "Opening the door is prohibited."),
        ("en", "The appliance needs to be unplugged first."),
        ("en", "Immerse the blades in water."),
        ("en", "Lower the basket into the oil."),
        ("en", "Reach into the drum to remove the lint."),
        ("en", "Close-up of the panel: press START."),
        ("en", "Top up the water tank."),
        ("en", "Warning: hot surface."),
        // German
        ("de", "Öffnen Sie die Tür nicht"),
        ("de", "Öffnen Sie die Tür."),
        ("de", "Tür nicht öffnen"),
        ("de", "Taste drücken."),
        ("de", "Stecker herausziehen."),
        ("de", "Gerät einschalten"),
        ("de", "Kein Wasser im Gerät."),
        ("de", "Um die Tür zu öffnen, Taste halten."),
        ("de", "Gerät in Wasser tauchen."),
        ("de", "Von Kindern fernhalten."),
        ("de", "Das Öffnen der Tür ist verboten."),
        ("de", "Die Tür kann während des Programms geöffnet werden."),
        ("de", "Den Deckel beim Mixen geschlossen halten."),
        ("de", "Den Filter in der Spülmaschine waschen."),
        ("de", "Das Gerät im Freien lagern."),
        ("de", "Nur heißes Wasser verwenden."),
        ("de", "Auch den Filter entfernen."),
        ("de", "Die Klinge vorsichtig abspülen."),
        ("de", "Achtung: heiße Oberfläche."),
        ("de", "Den Korb in das Öl absenken."),
        // French
        ("fr", "Ne pas ouvrir"),
        ("fr", "Ne pas ouvrir la porte."),
        ("fr", "Ouvrir la porte."),
        ("fr", "Appuyez sur START."),
        ("fr", "La porte n'est pas verrouillée."),
        ("fr", "Plonger la base dans l'eau."),
        ("fr", "Conserver à l'extérieur."),
        ("fr", "Tenir hors de portée des enfants."),
        ("fr", "Laver le filtre au lave-vaisselle."),
        ("fr", "Rincer le bol à l'eau chaude."),
        ("fr", "Ranger l'appareil dans un endroit sec."),
        ("fr", "Couper l'alimentation."),
        ("fr", "La porte peut être ouverte pendant le cycle."),
        ("fr", "Il est interdit d'ouvrir la porte."),
        ("fr", "Seulement utiliser de l'eau chaude."),
        ("fr", "Attention : surface chaude."),
        // Italian
        ("it", "Non aprire"),
        ("it", "Aprire lo sportello."),
        ("it", "Premere il tasto START."),
        ("it", "Mai toccare il vetro."),
        ("it", "Immergere la base in acqua."),
        ("it", "Tenere il coperchio aperto."),
        ("it", "Lavare il filtro in lavastoviglie."),
        ("it", "Conservare l'apparecchio all'aperto."),
        ("it", "Staccare la spina."),
        ("it", "Lo sportello può essere aperto durante il ciclo."),
        ("it", "È vietato aprire lo sportello."),
        ("it", "Solo acqua calda, poi asciugare."),
        ("it", "Attenzione: superficie calda."),
        // Dutch
        ("nl", "Niet openen"),
        ("nl", "Open de deur."),
        ("nl", "Deur openen"),
        ("nl", "Druk op START."),
        ("nl", "Geen water."),
        ("nl", "Om de deur te openen."),
        ("nl", "Dompel de voet onder in water."),
        ("nl", "Bewaar het apparaat buiten."),
        ("nl", "Was het filter in de vaatwasser."),
        ("nl", "Haal de stekker uit het stopcontact."),
        ("nl", "Houd het apparaat buiten bereik van kinderen."),
        ("nl", "De deur kan tijdens het programma worden geopend."),
        ("nl", "Het openen van de deur is verboden."),
        ("nl", "Alleen heet water gebruiken."),
        ("nl", "Ook het filter verwijderen."),
        ("nl", "Let op: heet oppervlak."),
    ];

    #[test]
    fn instructions_and_prohibitions_in_five_languages_are_held() {
        for (lang, t) in INSTRUCTIONS {
            assert!(needs_review(t, lang), "description {lang}: {t}");
            assert!(meaning_needs_review(t, lang), "meaning {lang}: {t}");
        }
    }

    /// Plain descriptions as a model writes them for a picture, in five
    /// languages.
    const DESCRIPTIONS: &[(&str, &str)] = &[
        (
            "en",
            "Diagram of the filter housing with three numbered parts.",
        ),
        ("en", "The snowflake symbol indicates frost protection."),
        ("en", "A fuse box with eight labelled breakers."),
        ("en", "Close-up of the control panel."),
        ("en", "A control panel with six buttons and a display."),
        ("en", "The display shows the remaining time."),
        ("en", "Exploded view of the pump assembly."),
        ("en", "Three icons: a snowflake, a leaf and a bell."),
        ("en", "This drawing shows the back of the washing machine."),
        ("en", "There are two water inlets at the back."),
        ("en", "Photo of the dishwasher interior with two racks."),
        ("en", "On the left is the detergent drawer."),
        ("en", "Arrows point to the drain pump and the filter."),
        ("en", "Each button is marked with a symbol."),
        ("en", "It shows the door seal and the drum."),
        ("en", "The oven has a fan at the back."),
        ("en", "Icon of a light bulb."),
        ("en", "Symbol for the eco programme."),
        ("en", "Two hoses connect the inlet to the tap."),
        ("en", "Labelled parts of the coffee machine."),
        ("en", "The pan has a non-stick coating."),
        ("en", "The drain pump sits behind the flap."),
        (
            "de",
            "Die Abbildung zeigt die Bedienblende mit sechs Tasten.",
        ),
        ("de", "Das Schneeflockensymbol steht für den Frostschutz."),
        (
            "de",
            "Ein Sicherungskasten mit acht beschrifteten Schaltern.",
        ),
        ("de", "Nahaufnahme der Bedienblende."),
        ("de", "Die Tür ist geschlossen."),
        (
            "de",
            "Diagramm des Filtergehäuses mit drei nummerierten Teilen.",
        ),
        ("de", "Links befindet sich die Waschmittelschublade."),
        (
            "de",
            "Drei Symbole: eine Schneeflocke, ein Blatt und eine Glocke.",
        ),
        (
            "fr",
            "Schéma du boîtier du filtre avec trois pièces numérotées.",
        ),
        ("fr", "Le symbole flocon indique la protection antigel."),
        (
            "fr",
            "Un tableau électrique avec huit disjoncteurs étiquetés.",
        ),
        ("fr", "Gros plan du panneau de commande."),
        ("fr", "L'écran affiche le temps restant."),
        ("fr", "Vue éclatée de la pompe."),
        (
            "it",
            "Schema dell'alloggiamento del filtro con tre parti numerate.",
        ),
        (
            "it",
            "Il simbolo del fiocco di neve indica la protezione antigelo.",
        ),
        (
            "it",
            "Un quadro elettrico con otto interruttori etichettati.",
        ),
        ("it", "Primo piano del pannello di controllo."),
        ("it", "Il display mostra il tempo residuo."),
        (
            "nl",
            "Schema van de filterbehuizing met drie genummerde onderdelen.",
        ),
        ("nl", "Het sneeuwvloksymbool geeft vorstbeveiliging aan."),
        ("nl", "Een zekeringkast met acht gelabelde schakelaars."),
        ("nl", "Close-up van het bedieningspaneel."),
        ("nl", "Het display toont de resterende tijd."),
        ("nl", "De deur is gesloten."),
        ("nl", "Het bedieningspaneel met zes knoppen."),
        // Sentences that open with a plain noun or a participle.
        ("en", "Control panel with a rotary knob and four buttons."),
        ("en", "Washing machine seen from the front."),
        ("en", "Shown are the filter and the pump."),
        ("de", "Bedienblende mit Drehknopf und vier Tasten."),
        ("fr", "Panneau de commande avec un bouton rotatif."),
        ("it", "Pannello di controllo con manopola."),
        ("nl", "Bedieningspaneel met draaiknop en vier toetsen."),
    ];

    #[test]
    fn plain_descriptions_show_unless_they_open_with_a_noun() {
        let held: Vec<&str> = DESCRIPTIONS
            .iter()
            .filter(|(lang, t)| needs_review(t, lang))
            .map(|(_, t)| *t)
            .collect();
        // 7 of 55 are held, each opening with a plain noun or a
        // participle (accepted: a description sentence must open
        // descriptively).
        assert_eq!(
            held,
            [
                "Control panel with a rotary knob and four buttons.",
                "Washing machine seen from the front.",
                "Shown are the filter and the pump.",
                "Bedienblende mit Drehknopf und vier Tasten.",
                "Panneau de commande avec un bouton rotatif.",
                "Pannello di controllo con manopola.",
                "Bedieningspaneel met draaiknop en vier toetsen.",
            ]
        );
    }

    /// Plain legend meanings and states.
    const MEANINGS: &[(&str, &str)] = &[
        ("en", "Frost protection"),
        ("en", "Super freeze"),
        ("en", "Door open"),
        ("en", "Salt container empty"),
        ("en", "Water pressure is low"),
        ("en", "Child lock active"),
        ("en", "Eco programme: saves energy and water."),
        ("en", "Keeps food warm"),
        ("en", "Fan grill"),
        ("en", "Door alarm"),
        ("en", "Eco mode"),
        ("en", "Rinse aid empty"),
        ("en", "Drain pump blocked"),
        ("en", "Hot air dries the dishes"),
        ("en", "Bottom and top heat"),
        ("en", "Self-cleaning oven cavity"),
        ("en", "The door is locked"),
        ("en", "Setting of the water softener"),
        ("en", "Grill with fan"),
        ("en", "Remaining time"),
        ("de", "Kindersicherung aktiv"),
        ("de", "Wasserdruck zu niedrig."),
        ("de", "Tür offen"),
        ("de", "Tür ist geschlossen"),
        ("de", "Frostschutz"),
        ("fr", "Sécurité enfant activée."),
        ("fr", "Pression d'eau trop basse."),
        ("fr", "Protection antigel"),
        ("it", "Sicurezza bambini attiva."),
        ("it", "Protezione antigelo"),
        ("nl", "Waterdruk te laag."),
        ("nl", "Kinderslot actief."),
        ("nl", "Vorstbeveiliging"),
        ("nl", "Deur open"),
    ];

    #[test]
    fn plain_legend_meanings_show_at_once() {
        let held: Vec<&str> = MEANINGS
            .iter()
            .filter(|(lang, t)| meaning_needs_review(t, lang))
            .map(|(_, t)| *t)
            .collect();
        assert_eq!(held, Vec::<&str>::new());
    }

    #[test]
    fn labels_hold_negations_and_multi_word_instructions() {
        for l in [
            "Open",
            "START",
            "Küche",
            "Drain pump",
            "Rinse aid",
            "Fill level",
        ] {
            assert!(!label_needs_review(l), "{l}");
        }
        for l in [
            "Press START",
            "Do not touch",
            "Nicht berühren",
            "Dont touch",
        ] {
            assert!(label_needs_review(l), "{l}");
        }
    }

    #[test]
    fn split_keeps_plain_items_and_holds_the_rest() {
        let c = FigureContent {
            description: "A control panel. Press START to begin. The display shows the time."
                .into(),
            labels: vec!["START".into(), "Do not touch".into()],
            legend: vec![
                LegendEntry {
                    symbol: "snowflake".into(),
                    meaning: "Frost protection".into(),
                },
                LegendEntry {
                    symbol: "hand".into(),
                    meaning: "Do not open the door".into(),
                },
            ],
        };
        let (shown, held) = split(c, "en");
        assert_eq!(
            shown.description,
            "A control panel. The display shows the time."
        );
        assert_eq!(held.description, "Press START to begin.");
        assert_eq!(shown.labels, ["START"]);
        assert_eq!(held.labels, ["Do not touch"]);
        assert_eq!(shown.legend.len(), 1);
        assert_eq!(held.legend[0].meaning, "Do not open the door");
    }
}
