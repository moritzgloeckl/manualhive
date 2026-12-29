//! A small multilingual fixture corpus (and a synthetic one for benchmarks),
//! written straight into SQLite through the repository functions. Used by
//! the search tests here and by the server's HTTP tests.

use manualhive_core::{DocType, extract_codes};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::pages::{self, Code, PageInput};
use manualhive_db::rusqlite::Connection;
use manualhive_db::spaces::DEFAULT_SPACE_ID;

/// Ids of the fixture corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Corpus {
    /// Device "Dishwasher", linked to [`Corpus::dishwasher_doc`].
    pub dishwasher: i64,
    /// Device "Coffee machine", linked to [`Corpus::coffee_doc`].
    pub coffee: i64,
    /// English dishwasher manual: p1 E2, p2 E24 + drain pump + filters,
    /// p3 descale, p4 filter, p5 unrelated.
    pub dishwasher_doc: i64,
    /// German coffee machine manual: p1 Entkalkung, p2 Störung F05.
    pub coffee_doc: i64,
    /// French scan (OCR): p1 `FO5` (an OCR'd F05), p2 détartrer, p3 `FOS`
    /// as OCR read it (no digit, so not a stored code).
    pub french_doc: i64,
}

pub const DISHWASHER_PAGES: &[&str] = &[
    "Error E2: the water supply is interrupted. Open the tap and check the inlet hose.",
    "Error E24: drain blocked. Clean the filters and check the drain pump for foreign objects.",
    "Descale the appliance every month. Start the descale programme with the descaler bottle.",
    "Remove the filter, rinse it under running water and refit it until it clicks.",
    "Loading the baskets: place cups upside down on the upper rack.",
];

pub const COFFEE_PAGES: &[&str] = &[
    "Entkalkung: Starten Sie das Programm zur Entkalkung, sobald die Anzeige leuchtet.",
    "Störung F05: Der Wassertank ist leer. Füllen Sie frisches Wasser ein.",
];

pub const FRENCH_PAGES: &[&str] = &[
    "Défaut FO5 : le réservoir d'eau est vide. Remplissez le réservoir.",
    "Il faut détartrer la cafetière régulièrement avec un produit adapté.",
    "Message FOS affiché : contactez le service après-vente.",
];

fn new_doc(conn: &Connection, n: u32, title: &str) -> i64 {
    documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: DEFAULT_SPACE_ID,
            sha256: format!("{n:064x}"),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: format!("{title}.pdf"),
            title: Some(title.into()),
            doc_type: DocType::Manual,
            provenance: Provenance::default(),
        },
    )
    .expect("insert document")
    .0
    .id
}

/// Stores a page with its language (`""`: unknown) and the codes the
/// extractor finds.
pub fn add_page(
    conn: &Connection,
    document_id: i64,
    page_no: i64,
    text: &str,
    lang: &str,
    ocr: bool,
) {
    let id = pages::upsert(
        conn,
        document_id,
        &PageInput {
            page_no,
            text: text.into(),
            lang: (!lang.is_empty()).then(|| lang.into()),
            has_text_layer: !ocr,
            ocr,
            ..Default::default()
        },
    )
    .expect("insert page");
    let codes: Vec<Code> = extract_codes(text)
        .into_iter()
        .map(|c| Code {
            raw: c.raw,
            normalized: c.normalized,
        })
        .collect();
    pages::set_codes(conn, id, &codes).expect("set codes");
}

fn device(conn: &Connection, name: &str) -> i64 {
    devices::create(
        conn,
        DEFAULT_SPACE_ID,
        &DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .expect("create device")
    .id
}

/// Writes the fixture corpus. The built-in synonym groups are removed, so
/// the corpus searches literally; tests add the groups they exercise.
pub fn insert_corpus(conn: &Connection) -> Corpus {
    conn.execute("DELETE FROM synonym_groups", [])
        .expect("clear synonyms");
    let dishwasher = device(conn, "Dishwasher");
    let coffee = device(conn, "Coffee machine");
    let dishwasher_doc = new_doc(conn, 1, "Dishwasher manual");
    let coffee_doc = new_doc(conn, 2, "Kaffeemaschine Anleitung");
    let french_doc = new_doc(conn, 3, "Cafetière notice (scan)");
    for (i, t) in DISHWASHER_PAGES.iter().enumerate() {
        add_page(conn, dishwasher_doc, i as i64 + 1, t, "en", false);
    }
    for (i, t) in COFFEE_PAGES.iter().enumerate() {
        add_page(conn, coffee_doc, i as i64 + 1, t, "de", false);
    }
    for (i, t) in FRENCH_PAGES.iter().enumerate() {
        add_page(conn, french_doc, i as i64 + 1, t, "fr", true);
    }
    documents::link(conn, dishwasher, dishwasher_doc).expect("link");
    documents::link(conn, coffee, coffee_doc).expect("link");
    Corpus {
        dishwasher,
        coffee,
        dishwasher_doc,
        coffee_doc,
        french_doc,
    }
}

/// Deterministic pseudo-random numbers (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Vocabulary of the synthetic corpus: real appliance words first (frequent),
/// then generated words (Zipf-like tail).
pub fn synthetic_vocabulary() -> Vec<String> {
    let mut v: Vec<String> = [
        "the",
        "and",
        "water",
        "filter",
        "descale",
        "pump",
        "drain",
        "door",
        "error",
        "press",
        "button",
        "display",
        "programme",
        "temperature",
        "clean",
        "check",
        "remove",
        "insert",
        "power",
        "supply",
        "hose",
        "tank",
        "valve",
        "heater",
        "sensor",
        "motor",
        "belt",
        "detergent",
        "rinse",
        "cycle",
        "timer",
        "lock",
        "child",
        "safety",
        "warranty",
        "service",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let syll = [
        "ka", "lo", "mi", "ter", "an", "vel", "dor", "pex", "si", "ru", "mon", "gal",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    while v.len() < 20_000 {
        let n = 2 + (rng.next() % 3) as usize;
        let w: String = (0..n)
            .map(|_| syll[(rng.next() % syll.len() as u64) as usize])
            .collect();
        v.push(w);
    }
    v
}

/// Writes `pages` synthetic pages (about `words` words each, Zipf-like word
/// frequencies, an error code on some pages) in documents of 100 pages,
/// half of them linked to one of 20 devices. One transaction.
pub fn insert_synthetic(conn: &mut Connection, pages_total: usize, words: usize) {
    let vocab = synthetic_vocabulary();
    let tx = conn.transaction().expect("transaction");
    let devs: Vec<i64> = (0..20)
        .map(|i| device(&tx, &format!("Device {i}")))
        .collect();
    let mut rng = Rng(42);
    let mut doc = 0;
    let langs = ["en", "de", "fr"];
    for p in 0..pages_total {
        if p % 100 == 0 {
            doc = new_doc(
                &tx,
                1000 + (p / 100) as u32,
                &format!("Synthetic {}", p / 100),
            );
            if (p / 100) % 2 == 0 {
                let d = devs[(p / 100) % devs.len()];
                documents::link(&tx, d, doc).expect("link");
            }
        }
        let mut text = String::with_capacity(words * 8);
        for _ in 0..words {
            // Zipf-ish: rank = vocab_len ^ u, u uniform in [0, 1).
            let u = (rng.next() % 1_000_000) as f64 / 1_000_000.0;
            let rank = ((vocab.len() as f64).powf(u) as usize).saturating_sub(1);
            text.push_str(&vocab[rank.min(vocab.len() - 1)]);
            text.push(' ');
        }
        if p % 7 == 0 {
            text.push_str(&format!("Error E{} ", rng.next() % 40));
        }
        let lang = langs[p % langs.len()];
        add_page(&tx, doc, (p % 100) as i64 + 1, &text, lang, false);
    }
    tx.commit().expect("commit");
}
