//! Redaction ("leave out prices and receipts"): the single choke point
//! [`redacted`] and the amount detector [`has_amount`].
//!
//! Every output of a redacted job (binder PDF, `facts.json`, `facts.csv`,
//! link stubs, ZIP entry names) is generated from the copy of the library
//! that [`redacted`] returns, never from the original. That copy holds no
//! price, no receipt (document, pin, essential reference or attachment)
//! and no free-text value that mentions an amount: such a value is
//! replaced as a whole by [`REDACTED`] (a custom field is dropped) instead
//! of cutting out only the number. The builders do not scrub anything
//! themselves, so a new output is redacted as long as it reads the library.
//!
//! Device and location names are kept as they are, everywhere they appear
//! (device pages, contents, bookmarks, cheat sheet headings): they name
//! things, and a price in a name is the user's choice. Everything else that
//! describes a device (brand, model, serial, notes) is scrubbed.
//!
//! The detector errs on the side of redacting ("3 pounds of salt" goes
//! too) but leaves technical text alone ("Euro 6", "RON 95", "F$1").

use std::sync::LazyLock;

use manualhive_core::DocType;
use manualhive_db::documents::Document;
use manualhive_db::warranty::AttachmentKind;
use regex::Regex;

use super::build::{Library, plain_markdown};

/// Printed instead of a value that mentions an amount.
pub const REDACTED: &str = "[redacted]";

/// Any of these signs redacts the value, number or not. (`$` is handled by
/// the pattern: "F$1" is an error code.)
const SIGNS: &[char] = &[
    '€', '£', '¥', '₹', '₣', '₽', '₺', '₩', '₪', '฿', '₴', '₱', '₫', '¢', '₦', '₡', '₲', '₵', '₸',
    '₼', '₾', '﷼',
];

/// ISO 4217 codes that are amounts before or after a number (any case).
/// CAD, AUD and RUB are words too ("3 cad drawings", "Rub 2 drops"), RON
/// is an octane rating and CT a part name: see [`AFTER_ONLY_UPPER`].
const CODES: &str = "eur|usd|gbp|chf|sek|nok|dkk|pln|czk|jpy|nzd|huf|bgn|hrk|isk|inr|cny|rmb|\
    hkd|sgd|zar|brl|mxn|uah|ils|krw|thb";

/// Codes that count only in capitals and only after a number ("30 CAD").
const AFTER_ONLY_UPPER: &str = "CAD|AUD|RUB";

/// Currency words: amounts only after a number ("6 Euro", not "Euro 6",
/// the emission class).
const WORDS: &str = "euros?|dollars?|bucks|pounds?|quid|francs?|franken|rappen|kronor|kroner|\
    krone|kronen|kr|zloty|złoty|zł|kč|yen|yuan|rupees?|cents?|pence|eurocents?|lei|forint";

/// Words that make a nearby number a price.
const PRICE_WORDS: &str = "paid|price|prices|priced|cost|costs|bought|purchase|purchased|total|\
    msrp|rrp|worth|valued|kostet|kostete|gekostet|gekauft|bezahlt|prix|payé";

static AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        // Code before a number: "EUR 120", "eur120", "EUR:199", "EUR=199".
        format!(r"\b(?i:{CODES}|kr)[.:=]?\s*\d"),
        // Code or word after a number: "120 EUR", "1 299 SEK", "6 Euro".
        format!(r"\d\s*(?i:{CODES}|{WORDS})\b"),
        format!(r"\d\s*(?:{AFTER_ONLY_UPPER}|Ft)\b"),
        // Other prefixes: "Rs 500", "Rs. 500", "Fr. 49", "SFr 49".
        // "Fr 49" and "Fr. 49" (capitalised only).
        r"\bRs\.?\s*\d|\bS?Fr\.?\s*\d".to_owned(),
        // Turkish lira and the old German mark after a number (capitalised
        // only): "499 TL", "499 Mark", "50 DM".
        r"\d\s*(?:TL|Mark|DM)\b".to_owned(),
        // Dollars: "$5", "US$ 5", "5$" (but not "F$1").
        r"(?:^|[^\p{L}\p{N}])(?:US|AU|A|C|CA|NZ|HK|S|R|NT|MX)?\$\s*\d|\d\s*\$".to_owned(),
        // A grouped number with two decimals is an amount on its own:
        // "1.299,00", "1,299.00", "1'299.00".
        r"\b\d{1,3}(?:(?:\.\d{3})+,|(?:,\d{3})+\.|(?:'\d{3})+\.)\d{2}\b".to_owned(),
        // "199,-", "199.–", "49.-".
        r"\d[.,]\s?[-–—](?:$|[^\d])".to_owned(),
        // A price word near a number: "paid 199", "Bought for: 1.299,00",
        // "für 499 gekauft".
        format!(r"\b(?i:{PRICE_WORDS})\b[^\d\n]{{0,24}}\d"),
        // German compounds: "Kaufpreis 499", "Neupreis: 1299",
        // "Reparaturkosten 80".
        r"(?i:\w*(?:preis|preise|kosten))\b[^\d\n]{0,24}\d".to_owned(),
        r"\d[^\d\n]{0,16}\b(?i:gekauft|bezahlt|gekostet|paid)\b".to_owned(),
        // "for 49.99", "for 1299,00": a number with two decimals after "for".
        r"\b(?i:for|für)\s+\d+[.,]\d{2}\b".to_owned(),
    ];
    Regex::new(&patterns.join("|")).expect("valid amount pattern")
});

/// Whether `text` mentions an amount of money.
pub fn has_amount(text: &str) -> bool {
    text.contains(SIGNS) || AMOUNT.is_match(text)
}

/// `text`, or [`REDACTED`] when it mentions an amount.
pub fn scrub(text: &str) -> String {
    if has_amount(text) {
        REDACTED.to_owned()
    } else {
        text.to_owned()
    }
}

fn scrub_opt(text: &mut Option<String>) {
    if let Some(t) = text {
        *t = scrub(t);
    }
}

fn scrub_in(text: &mut String) {
    if has_amount(text) {
        *text = REDACTED.to_owned();
    }
}

/// Whether a custom field must go when redacting: its key names a price,
/// or its key or value mentions an amount.
pub fn price_field(key: &str, value: &str) -> bool {
    const KEY_WORDS: &[&str] = &[
        "price", "cost", "paid", "amount", "value", "bought", "purchase", "msrp", "rrp", "total",
        "preis", "kosten", "betrag", "wert", "gekauft", "bezahlt", "prix", "coût", "cout",
        "montant", "prezzo", "precio", "pris", "prijs", "cena",
    ];
    let key = key.to_lowercase();
    KEY_WORDS.iter().any(|w| key.contains(w)) || has_amount(value) || has_amount(&key)
}

fn custom_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A document as a redacted output may show it: its title (display title,
/// PDF metadata title and file name) replaced as a whole when any of them
/// mentions an amount; a link document's notes and timestamp labels
/// scrubbed.
fn redact_document(mut doc: Document) -> Document {
    let display = manualhive_core::display_title(
        doc.title.as_deref(),
        doc.pdf_metadata
            .as_ref()
            .and_then(|m| m.get("Title"))
            .and_then(|t| t.as_str()),
        &doc.original_filename,
    );
    let named = [Some(display.as_str()), doc.title.as_deref()]
        .into_iter()
        .flatten()
        .chain([doc.original_filename.as_str()])
        .any(has_amount);
    if named {
        doc.title = Some(REDACTED.to_owned());
        doc.original_filename = REDACTED.to_owned();
    } else {
        doc.title = Some(display);
    }
    // Nothing else of the metadata is printed; drop it so nothing can be.
    doc.pdf_metadata = None;
    doc.import = None;
    doc.error = None;
    if let Some(source) = &doc.provenance.source_url
        && has_amount(source)
    {
        doc.provenance.source_url = None;
    }
    if let Some(link) = doc.link.as_mut() {
        link.url = redact_url(&link.url);
        scrub_in(&mut link.notes);
        for ts in &mut link.timestamps {
            scrub_in(&mut ts.label);
        }
    }
    doc
}

/// A link target as a redacted output may show it: unchanged without an
/// amount; without its query string and fragment ("?price=499") when the
/// amount is there; only the site (`https://host/`) when the path itself
/// mentions one; [`REDACTED`] when even that does (or it does not parse).
pub fn redact_url(url: &str) -> String {
    if !has_amount(url) {
        return url.to_owned();
    }
    let Ok(mut parsed) = url::Url::parse(url) else {
        return REDACTED.to_owned();
    };
    parsed.set_query(None);
    parsed.set_fragment(None);
    if !has_amount(parsed.as_str()) {
        return parsed.into();
    }
    parsed.set_path("/");
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    if has_amount(parsed.as_str()) {
        REDACTED.to_owned()
    } else {
        parsed.into()
    }
}

/// The library as every redacted output must see it (see the module docs).
pub fn redacted(mut lib: Library) -> Library {
    // Cheat sheet lines that mention an amount go; the sheet's subtitle
    // (brand and model) and manual titles are scrubbed like the device's
    // brand and model and the documents' titles. Its name is the device
    // name, kept as on the device's own page (see the module docs).
    for sheet in lib.cheat.values_mut() {
        crate::cheat::without_amounts(sheet);
        scrub_in(&mut sheet.subtitle);
        for l in sheet.sections.iter_mut().flat_map(|s| s.lines.iter_mut()) {
            scrub_in(&mut l.document_title);
        }
    }
    // Receipts go entirely.
    let receipts: std::collections::HashSet<i64> = lib
        .catalog
        .documents
        .iter()
        .filter(|d| d.doc_type == DocType::Receipt)
        .map(|d| d.id)
        .collect();
    lib.catalog.documents.retain(|d| !receipts.contains(&d.id));
    lib.catalog.links.retain(|(_, doc)| !receipts.contains(doc));
    lib.catalog.documents = std::mem::take(&mut lib.catalog.documents)
        .into_iter()
        .map(redact_document)
        .collect();
    lib.catalog
        .attachments
        .retain(|a| a.kind != AttachmentKind::Receipt);
    for a in &mut lib.catalog.attachments {
        scrub_in(&mut a.filename);
    }

    for d in &mut lib.catalog.devices {
        scrub_opt(&mut d.brand);
        let dev = &mut d.device;
        dev.price_cents = None;
        dev.currency = None;
        for field in [
            &mut dev.model,
            &mut dev.model_normalized,
            &mut dev.serial,
            &mut dev.category,
            &mut dev.device_type,
            &mut dev.seller,
            &mut dev.warranty_notes,
            &mut dev.icon_emoji,
        ] {
            scrub_opt(field);
        }
        dev.custom_fields
            .retain(|k, v| !price_field(k, &custom_text(v)));
    }

    for pins in lib.pins.values_mut() {
        pins.retain(|p| !receipts.contains(&p.document_id));
        for p in pins {
            scrub_in(&mut p.title);
        }
    }
    for cards in lib.cards.values_mut() {
        cards.retain(|c| !c.document_id.is_some_and(|d| receipts.contains(&d)));
        for c in cards {
            scrub_in(&mut c.code);
            scrub_in(&mut c.meaning);
            scrub_in(&mut c.remedy);
        }
    }
    for tasks in lib.tasks.values_mut() {
        for t in tasks {
            scrub_in(&mut t.title);
            scrub_opt(&mut t.assignee_name);
            scrub_opt(&mut t.notes);
            if t.document_id.is_some_and(|d| receipts.contains(&d)) {
                t.document_id = None;
                t.page_no = None;
            }
        }
    }
    for e in &mut lib.essentials {
        scrub_in(&mut e.title);
        if has_amount(&e.body) || has_amount(&plain_markdown(&e.body)) {
            e.body = REDACTED.to_owned();
        }
        if e.document_id.is_some_and(|d| receipts.contains(&d)) {
            e.document_id = None;
            e.page_no = None;
        }
    }
    for notes in lib.notes.values_mut() {
        for n in notes {
            n.author = None;
            n.author_id = None;
            if has_amount(&n.body) || has_amount(&plain_markdown(&n.body)) {
                n.body = REDACTED.to_owned();
            }
        }
    }
    scrub_in(&mut lib.settings.household_name);
    lib.redacted = true;
    lib
}

/// What a share link's guest may see of one document (its redacted copy,
/// see [`for_guests`]); `None` for receipts and warranty papers. For the
/// pages that show a single manual without loading the library.
pub fn guest_document(doc: Document) -> Option<Document> {
    if crate::lan::HIDDEN_DOC_TYPES.contains(&doc.doc_type) {
        return None;
    }
    let mut doc = redact_document(doc);
    guest_fields(&mut doc);
    Some(doc)
}

/// Drops a (redacted) document's fields guests never see.
fn guest_fields(d: &mut Document) {
    d.import = None;
    d.external_ref = None;
    d.paperless = None;
    d.found_by = None;
    if let Some(link) = d.link.as_mut() {
        // A saved copy is the household's, not an official link.
        link.snapshot = None;
    }
}

/// The library as a guest of a share link may see it: the
/// [`redacted`] copy without anything else that is the household's own
/// business. Receipts and warranty papers go entirely (documents, links,
/// pins, cards, essential references; hidden types), and so do
/// attachments, maintenance tasks (schedules, assignees), cheat sheets
/// (AI text), serial numbers, purchase and warranty dates, custom
/// fields, photos, sticker codes, integration links and the continuity
/// kit's texts. The guest pages are generated from this copy only.
pub fn for_guests(lib: Library) -> Library {
    let mut lib = redacted(lib);
    let hidden: std::collections::HashSet<i64> = lib
        .catalog
        .documents
        .iter()
        .filter(|d| crate::lan::HIDDEN_DOC_TYPES.contains(&d.doc_type))
        .map(|d| d.id)
        .collect();
    lib.catalog.documents.retain(|d| !hidden.contains(&d.id));
    lib.catalog.links.retain(|(_, doc)| !hidden.contains(doc));
    for d in &mut lib.catalog.documents {
        guest_fields(d);
    }
    lib.catalog.attachments.clear();
    lib.tasks.clear();
    lib.cheat.clear();
    for pins in lib.pins.values_mut() {
        pins.retain(|p| !hidden.contains(&p.document_id));
    }
    for cards in lib.cards.values_mut() {
        cards.retain(|c| !c.document_id.is_some_and(|d| hidden.contains(&d)));
    }
    for e in &mut lib.essentials {
        if e.document_id.is_some_and(|d| hidden.contains(&d)) {
            e.document_id = None;
            e.page_no = None;
        }
    }
    for d in &mut lib.catalog.devices {
        d.labels.clear();
        let dev = &mut d.device;
        dev.serial = None;
        dev.purchase_date = None;
        dev.warranty_end = None;
        dev.warranty_start = None;
        dev.warranty_notes = None;
        dev.seller = None;
        dev.custom_fields.clear();
        dev.photo_sha256 = None;
        dev.photo_mime = None;
        dev.homebox = None;
        dev.ha_device_id = None;
    }
    let household_name = std::mem::take(&mut lib.settings.household_name);
    lib.settings = super::Settings {
        household_name,
        ..Default::default()
    };
    lib
}

/// Most fault-history entries a technician pass shows (newest first).
pub const TECHNICIAN_LOG_ENTRIES: usize = 50;

/// One device-log entry as a technician pass shows it: when, what
/// kind and the description (replaced as a whole by [`REDACTED`] when it
/// mentions an amount). Never its cost, currency, who did it (a family
/// member, a shop) or who wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TechnicianLogEntry {
    pub kind: manualhive_db::warranty::LogKind,
    /// `YYYY-MM-DD`
    pub date: String,
    pub description: String,
}

/// What a technician pass shows beyond the [`for_guests`] library, for its
/// one device only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicianFacts {
    /// The serial number: the one value [`for_guests`] drops that a
    /// technician pass lets through (a repair needs it). Not scrubbed for
    /// amounts: it is an identifier, printed as stored.
    pub serial: Option<String>,
    /// The device log, newest first, at most [`TECHNICIAN_LOG_ENTRIES`].
    pub log: Vec<TechnicianLogEntry>,
    /// The names the page must not show ([`private_names`]): taken out of
    /// the device name and location with [`without_names`].
    pub names: Vec<String>,
}

/// Names shorter than this many characters are matched case-sensitively:
/// "Bo" or "Max" written as a name, but not "max spin".
const SHORT_NAME: usize = 4;

/// Usernames and name parts that are ordinary words, never redacted on
/// their own: "Admin panel error E24" stays readable.
const GENERIC_NAMES: &[&str] = &[
    "admin",
    "administrator",
    "root",
    "user",
    "users",
    "guest",
    "test",
    "tester",
    "home",
    "house",
    "household",
    "family",
    "owner",
    "demo",
    "default",
    "manualhive",
    "homeassistant",
    "hass",
    "pi",
    "dietpi",
    "unraid",
    "editor",
    "reader",
    "kitchen",
];

/// Whether `hay[start..end]` is a whole word.
fn whole_word(hay: &str, start: usize, end: usize) -> bool {
    let before = hay[..start].chars().next_back();
    let after = hay[end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

/// Whether `needle` occurs in `hay` as a whole word.
fn has_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(at) = hay[from..].find(needle) {
        let start = from + at;
        if whole_word(hay, start, start + needle.len()) {
            return true;
        }
        from = start + hay[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// `name` with its first letter upper-case and the rest lower-case.
fn title_case(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |first| {
        first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect()
    })
}

/// Whether `text` names one of `names` as a whole word: "Bob" matches
/// "asked bob." but not "Bobbin". Names shorter than [`SHORT_NAME`]
/// characters are matched case-sensitively, as written in title case
/// ("Bo") or upper case ("BO"), so a short name that is also a word ("max")
/// does not hide an ordinary sentence.
fn mentions(text: &str, names: &[String]) -> bool {
    let lower = text.to_lowercase();
    names.iter().any(|name| {
        let name = name.trim();
        let len = name.chars().count();
        if len < 2 {
            false
        } else if len < SHORT_NAME {
            has_word(text, &title_case(name)) || has_word(text, &name.to_uppercase())
        } else {
            has_word(&lower, &name.to_lowercase())
        }
    })
}

/// The alphanumeric words of `text` with their byte ranges.
fn words_of(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(st)) => {
                out.push((st, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(st) = start {
        out.push((st, text.len()));
    }
    out
}

/// `text` with every whole-word occurrence of one of `names` replaced by
/// [`REDACTED`] and the rest kept: for short labels a technician
/// needs, such as the device name or its location ("Ben's room" →
/// "[redacted]'s room"). Matching follows [`mentions`]: case-insensitive,
/// names shorter than [`SHORT_NAME`] characters only in title case or
/// capitals; a name of several words matches the same words in a row.
pub fn without_names(text: &str, names: &[String]) -> String {
    let words = words_of(text);
    let mut hidden = vec![false; words.len()];
    for name in names {
        let name = name.trim();
        let len = name.chars().count();
        if len < 2 {
            continue;
        }
        let parts: Vec<&str> = words_of(name).iter().map(|&(a, b)| &name[a..b]).collect();
        if parts.is_empty() || parts.len() > words.len() {
            continue;
        }
        let same = |word: &str, part: &str| {
            if len < SHORT_NAME {
                word == title_case(part) || word == part.to_uppercase()
            } else {
                word.to_lowercase() == part.to_lowercase()
            }
        };
        for at in 0..=words.len() - parts.len() {
            if parts
                .iter()
                .enumerate()
                .all(|(k, part)| same(&text[words[at + k].0..words[at + k].1], part))
            {
                hidden[at..at + parts.len()].fill(true);
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    let mut i = 0;
    while i < words.len() {
        if !hidden[i] {
            i += 1;
            continue;
        }
        // A run of hidden words (and what lies between them) is one
        // [redacted].
        let start = words[i].0;
        let mut end = words[i].1;
        while i + 1 < words.len() && hidden[i + 1] {
            i += 1;
            end = words[i].1;
        }
        out.push_str(&text[pos..start]);
        out.push_str(REDACTED);
        pos = end;
        i += 1;
    }
    out.push_str(&text[pos..]);
    out
}

/// Whether `name` is a generic word that is never redacted on its own.
fn generic(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    GENERIC_NAMES.contains(&lower.as_str())
}

/// The names a technician pass must not show: the
/// device's seller and every household member's username, display name
/// and every part of the display name, except generic words such as
/// "admin" (see `GENERIC_NAMES`).
pub fn private_names(
    device: &manualhive_db::devices::Device,
    users: &[manualhive_db::users::User],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(seller) = device.seller.as_deref().map(str::trim) {
        names.push(seller.to_owned());
    }
    for u in users {
        names.push(u.username.clone());
        names.extend(
            u.username
                .split(|c: char| !c.is_alphanumeric())
                .map(str::to_owned),
        );
        if let Some(d) = u.display_name.as_deref() {
            names.push(d.to_owned());
            names.extend(d.split(|c: char| !c.is_alphanumeric()).map(str::to_owned));
        }
    }
    names.retain(|n| n.trim().chars().count() >= 2 && !generic(n));
    names.sort();
    names.dedup();
    names
}

/// The technician-pass extras of `device` (the link's own device; the
/// caller never passes another): its serial number and its device log
/// without prices, people or anything else of the household's business.
/// A description that mentions an amount or one of `names` (see
/// [`private_names`]) is replaced as a whole by [`REDACTED`].
pub fn for_technician(
    device: &manualhive_db::devices::Device,
    log: Vec<manualhive_db::warranty::LogEntry>,
    names: &[String],
) -> TechnicianFacts {
    let serial = device
        .serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let log = log
        .into_iter()
        .take(TECHNICIAN_LOG_ENTRIES)
        .map(|e| TechnicianLogEntry {
            kind: e.kind,
            description: if has_amount(&e.description) || mentions(&e.description, names) {
                REDACTED.to_owned()
            } else {
                e.description
            },
            date: e.date,
        })
        .collect();
    TechnicianFacts {
        serial,
        log,
        names: names.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_taken_out_of_labels_and_the_rest_stays() {
        let names: Vec<String> = [
            "Ben Müller",
            "Ben",
            "Müller",
            "bmueller",
            "Bo",
            "Elektro Maier",
        ]
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
        let cases = [
            ("Ben's room", "[redacted]'s room"),
            // Short names only with a capital, long ones in any case.
            ("ben's room", "ben's room"),
            ("ben müller's room", "[redacted]'s room"),
            ("Kitchen", "Kitchen"),
            ("Benchtop", "Benchtop"),
            ("House › Ben Müller's flat", "House › [redacted]'s flat"),
            ("Bo's dryer", "[redacted]'s dryer"),
            ("bo dryer", "bo dryer"),
            ("Dryer from Elektro Maier", "Dryer from [redacted]"),
            ("Elektro panel", "Elektro panel"),
            ("BMUELLER desk", "[redacted] desk"),
            ("", ""),
        ];
        for (text, want) in cases {
            assert_eq!(without_names(text, &names), want, "{text:?}");
        }
        assert_eq!(without_names("Ben's room", &[]), "Ben's room");
    }

    #[test]
    fn technician_facts_keep_the_serial_and_drop_prices_and_people() {
        use manualhive_db::warranty::{LogEntry, LogKind};
        let conn = manualhive_db::open_in_memory().unwrap();
        let dev = manualhive_db::devices::create(
            &conn,
            manualhive_db::spaces::DEFAULT_SPACE_ID,
            &manualhive_db::devices::DeviceInput {
                name: "Dryer".into(),
                serial: Some(" SN 12 34 ".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let dev_id = dev.id;
        let entry = |id: i64, text: &str| LogEntry {
            id,
            device_id: dev_id,
            kind: LogKind::Repair,
            date: "2026-01-02".into(),
            description: text.into(),
            cost_cents: Some(9900),
            currency: Some("EUR".into()),
            who: Some("Uncle Bob".into()),
            task_id: None,
            created_at: 0,
            updated_at: 0,
        };
        let log: Vec<LogEntry> = (0..60)
            .map(|i| {
                entry(
                    i,
                    if i == 0 {
                        "Drum fixed for 99 EUR"
                    } else {
                        "Belt"
                    },
                )
            })
            .collect();
        let f = for_technician(&dev, log, &[]);
        assert_eq!(f.serial.as_deref(), Some("SN 12 34"));
        assert_eq!(f.log.len(), TECHNICIAN_LOG_ENTRIES);
        assert_eq!(f.log[0].description, REDACTED);
        assert_eq!(f.log[1].description, "Belt");
        assert_eq!(f.log[0].kind, LogKind::Repair);

        // The seller and the household's people are scrubbed too.
        let mut dev = dev;
        dev.seller = Some("Elektro Maier".into());
        let user = |name: &str, display: Option<&str>| manualhive_db::users::User {
            id: 1,
            username: name.into(),
            display_name: display.map(str::to_owned),
            role: manualhive_core::domain::Role::Editor,
            disabled: false,
            language_only: None,
            email: None,
            created_at: 0,
            updated_at: 0,
        };
        let names = private_names(
            &dev,
            &[user("anna", Some("Anna Schmidt")), user("kim", None)],
        );
        let texts = [
            "Bought at elektro maier, door seal",
            "Anna replaced the filter",
            "Schmidt: noisy pump",
            "KIM says E24",
            "Annabelle the cat sat on it",
            "Door hinge loose",
        ];
        let log: Vec<LogEntry> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| entry(i as i64, t))
            .collect();
        let f = for_technician(&dev, log, &names);
        let got: Vec<&str> = f.log.iter().map(|e| e.description.as_str()).collect();
        assert_eq!(
            got,
            [
                REDACTED,
                REDACTED,
                REDACTED,
                REDACTED,
                "Annabelle the cat sat on it",
                "Door hinge loose"
            ]
        );

        // Short names are case-sensitive, generic usernames and name parts
        // are skipped.
        let names = private_names(
            &dev,
            &[
                user("bo", Some("Bo Larsson")),
                user("admin", Some("Max Admin")),
                user("root", None),
            ],
        );
        let texts = [
            "Bo checked the hose",
            "BO: hose ok",
            "Pump failed at max spin",
            "Max reset it",
            "Admin panel error E24",
            "root cause: limescale",
            "Larsson noticed the leak",
            "bob the drum",
        ];
        let log: Vec<LogEntry> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| entry(i as i64, t))
            .collect();
        let f = for_technician(&dev, log, &names);
        let got: Vec<&str> = f.log.iter().map(|e| e.description.as_str()).collect();
        assert_eq!(
            got,
            [
                REDACTED,
                REDACTED,
                "Pump failed at max spin",
                REDACTED,
                "Admin panel error E24",
                "root cause: limescale",
                REDACTED,
                "bob the drum",
            ]
        );
    }

    #[test]
    fn amounts_are_found() {
        for t in [
            "Extended 3 years, paid 199 EUR",
            "cost me 120 EUR",
            "EUR 120",
            "eur120",
            "EUR:199",
            "EUR=199",
            "USD 1,299.00",
            "1.299,00 Euro",
            "1,299.00 dollars",
            "1 299 SEK",
            "CHF 49.-",
            "about 30 €",
            "$5",
            "US$ 5",
            "5$",
            "kostete 49,99 Euro",
            "12 kr",
            "kr 1 000",
            "350 Kč",
            "99 zł",
            "1299 JPY",
            "20 AUD and 30 CAD",
            "500 RUB",
            "price was 20 GBP",
            "PLN 400",
            "NOK 1 000",
            "DKK 75",
            "CZK 990",
            // Price words with a bare number.
            "paid 199",
            "Price: 20",
            "costs 35",
            "Bought for: 1.299,00",
            "bought for 80",
            "purchased at 120",
            "Total 499",
            "MSRP 999",
            "Preis 49",
            "Kosten 30",
            "für 20 gekauft",
            "prix 15",
            // Grouped numbers with two decimals on their own.
            "1.299,00",
            "1,299.00",
            "1'299.00",
            // Dash notation.
            "199,-",
            "199.–",
            "49.- incl. delivery",
            // More currencies.
            "Rs 500",
            "Rs. 500",
            "Fr. 49",
            "SFr 49",
            "SFr. 49",
            "5000 Ft",
            "200 lei",
            "6 Euro",
            // Round-3 misses: compounds, participles, more currencies.
            "Kaufpreis 499",
            "Neupreis 1299",
            "Neupreis: 1.299",
            "gekostet 499 Mark",
            "hat 499 Mark gekostet",
            "for 49.99",
            "worth 500",
            "valued at 300",
            "499 TL",
            "Fr 49",
            "50 DM",
        ] {
            assert!(has_amount(t), "{t}");
        }
    }

    #[test]
    fn ordinary_text_is_kept() {
        for t in [
            "white",
            "Extended 3 years",
            "Descale every 3 months",
            "Model SMV4HCX48E",
            "Try 3 times, then call 0800 123 456",
            "Europe plug, 230 V",
            "Kitchen › Under the sink",
            "Eurostar trip",
            // Round-2 false positives.
            "Rub 2 drops of oil",
            "3 cad drawings",
            "CT 100 sensor",
            "Euro 6",
            "Euro 6 emission class",
            "RON 95",
            "Super 95 RON",
            "AUD 2 port",
            "F$1",
            "Error code F$1",
            "EUR-1200",
            "220 V",
            "2,5 kW",
            "10 bar",
            "E24",
            "2019",
            "10 ft cable",
            "Version 1.2.3",
            "5 percent",
            "Mark II",
            "Turn for 2 minutes",
        ] {
            assert!(!has_amount(t), "{t}");
        }
    }

    #[test]
    fn scrub_drops_the_whole_value() {
        assert_eq!(scrub("paid 199 EUR at the shop"), REDACTED);
        assert_eq!(scrub("blue"), "blue");
    }

    #[test]
    fn link_urls_lose_amounts() {
        assert_eq!(
            redact_url("https://shop.example/manual.pdf"),
            "https://shop.example/manual.pdf"
        );
        assert_eq!(
            redact_url("https://shop.example/item/42?price=499&ref=x#buy"),
            "https://shop.example/item/42"
        );
        assert_eq!(
            redact_url("https://shop.example/paid-499-eur/item"),
            "https://shop.example/"
        );
        assert_eq!(redact_url("not a url, cost 499"), REDACTED);
    }

    #[test]
    fn price_fields() {
        assert!(price_field("Price", "12"));
        assert!(price_field("Kaufpreis", "12"));
        assert!(price_field("Bought for", "1.299,00"));
        assert!(price_field("Purchase", "499"));
        assert!(price_field("Notes", "cost me 120 EUR"));
        assert!(price_field("Note", "about 30 €"));
        assert!(!price_field("Colour", "white"));
        assert!(!price_field("Emission class", "Euro 6"));
    }
}
