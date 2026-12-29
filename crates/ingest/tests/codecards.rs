//! Error-code cards from a generated manual with error-code tables in
//! two languages and one scanned (OCR'd) table, through the real pipeline:
//! PDFium, tesseract, a real SQLite file. Skips (with a message) when PDFium
//! or tesseract is missing, unless MANUALHIVE_REQUIRE_PDFIUM=1 /
//! MANUALHIVE_REQUIRE_TESSERACT=1 (set in CI).

use std::sync::Arc;
use std::time::Duration;

use manualhive_core::store::path_for;
use manualhive_db::code_cards::{self, CardStatus, CardUpdate};
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::{Database, settings};
use manualhive_ingest::pipeline::{self, IngestConfig};
use manualhive_ingest::{Ingest, fixtures, ocr, pdf};
use sha2::{Digest, Sha256};

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh)");
    false
}

fn tesseract_or_skip(test: &str) -> bool {
    if !pdfium_or_skip(test) {
        return false;
    }
    if ocr::tesseract().is_some() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_TESSERACT").as_deref() == Ok("1") {
        panic!("{test}: tesseract is required (MANUALHIVE_REQUIRE_TESSERACT=1) but not found");
    }
    eprintln!("SKIPPED {test}: tesseract not found (apt-get install tesseract-ocr)");
    false
}

struct Env {
    dir: tempfile::TempDir,
    db: Database,
    ingest: Arc<Ingest>,
}

fn env_with(batch: usize, ocr_timeout: Duration, languages: &[&str]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    settings::set(&db.connect().unwrap(), settings::LANGUAGES, languages).unwrap();
    let cfg = IngestConfig {
        store_dir: dir.path().join("store"),
        derived_dir: dir.path().join("derived"),
        cache_dir: dir.path().join("cache"),
        workers: 1,
        max_pages: 5000,
        batch,
        ocr_timeout,
    };
    let ingest = Ingest::new(db.clone(), cfg);
    Env { dir, db, ingest }
}

fn env(languages: &[&str]) -> Env {
    env_with(16, Duration::from_secs(120), languages)
}

impl Env {
    fn add(&self, bytes: &[u8], name: &str) -> i64 {
        let sha: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = path_for(&self.dir.path().join("store"), &sha).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let conn = self.db.connect().unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: 1,
                sha256: sha,
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: name.into(),
                title: None,
                doc_type: manualhive_core::DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap();
        pipeline::enqueue_document(&conn, doc.id).unwrap();
        doc.id
    }

    fn cards(&self, doc: i64) -> Vec<code_cards::Card> {
        code_cards::for_document(&self.db.connect().unwrap(), doc).unwrap()
    }
}

/// Lowercase, letters and digits only: compares texts across OCR spacing.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[test]
fn error_code_tables_become_suggested_cards() {
    if !tesseract_or_skip("error_code_tables_become_suggested_cards") {
        return;
    }
    let e = env(&["en", "de"]);
    let pdf = fixtures::code_table_document().unwrap().to_bytes();
    let doc = e.add(&pdf, "dw500.pdf");
    e.ingest.run_until_idle().unwrap();
    let conn = e.db.connect().unwrap();
    let page = |n| manualhive_db::pages::get(&conn, doc, n).unwrap();
    assert!(page(4).ocr, "page 4 is a scan and was OCR'd");
    assert!(!page(2).ocr);

    let cards = e.cards(doc);
    let mut correct = 0;
    let mut misses = Vec::new();
    for &(page_no, code, meaning, remedy) in fixtures::CODE_TABLE_ROWS {
        let key = manualhive_core::normalize_code(code);
        let hit = cards.iter().find(|c| {
            c.page_no == Some(page_no) && c.code_key == key && squash(&c.meaning) == squash(meaning)
        });
        match hit {
            Some(c) => {
                correct += 1;
                assert_eq!(c.status, CardStatus::Suggested);
                // Multi-line remedies are joined (OCR may misread a letter;
                // born-digital pages must match exactly).
                if page_no != 4 {
                    assert_eq!(c.remedy, remedy.join(" "), "{code} on page {page_no}");
                    assert_eq!(c.code, code);
                }
            }
            None => misses.push(format!("p{page_no} {code} {meaning}")),
        }
    }
    let total = fixtures::CODE_TABLE_ROWS.len();
    assert!(
        correct * 10 >= total * 9,
        "{correct}/{total} rows became correct cards; missing: {misses:?}; cards: {:#?}",
        cards
            .iter()
            .map(|c| (c.page_no, &c.code, &c.meaning, &c.remedy))
            .collect::<Vec<_>>()
    );
    // Prose mentions on page 1 ("press E to start", "shows E24, clean…",
    // "E24 means…", screws and voltages) are not cards, and nothing beyond
    // the table rows was invented.
    assert!(
        cards.iter().all(|c| c.page_no != Some(1)),
        "{:?}",
        cards
            .iter()
            .filter(|c| c.page_no == Some(1))
            .collect::<Vec<_>>()
    );
    assert!(
        cards.len() <= total,
        "{} cards for {total} rows",
        cards.len()
    );
    // Two languages: the German page's cards carry its language.
    let de = cards.iter().find(|c| c.page_no == Some(3)).unwrap();
    assert_eq!(de.lang.as_deref(), Some("de"));

    // Confirm, hide and edit, then process the document again: the user's
    // work survives, untouched suggestions are re-created.
    let find = |code: &str, page: i64| {
        e.cards(doc)
            .into_iter()
            .find(|c| c.code == code && c.page_no == Some(page))
            .unwrap()
    };
    let e2 = find("E2", 2).id;
    let e20 = find("E20", 2).id;
    let e24 = find("E24", 2).id;
    let upd = |id, u: CardUpdate| code_cards::update(&conn, id, &u).unwrap();
    upd(
        e2,
        CardUpdate {
            status: Some(CardStatus::Confirmed),
            ..Default::default()
        },
    );
    upd(
        e20,
        CardUpdate {
            status: Some(CardStatus::Hidden),
            ..Default::default()
        },
    );
    upd(
        e24,
        CardUpdate {
            remedy: Some("Rinse the filter under hot water.".into()),
            ..Default::default()
        },
    );
    let before = e.cards(doc).len();
    pipeline::enqueue_document(&conn, doc).unwrap();
    e.ingest.run_until_idle().unwrap();
    let after = e.cards(doc);
    assert_eq!(after.len(), before);
    let get = |id| after.iter().find(|c| c.id == id).unwrap();
    assert_eq!(get(e2).status, CardStatus::Confirmed);
    assert_eq!(get(e20).status, CardStatus::Hidden);
    assert_eq!(get(e24).remedy, "Rinse the filter under hot water.");
    assert!(get(e24).user_edited);
}

#[test]
fn cards_are_extracted_for_a_library_from_before_code_cards() {
    if !pdfium_or_skip("cards_are_extracted_for_a_library_from_before_code_cards") {
        return;
    }
    let e = env(&["en", "de"]);
    let doc = e.add(&fixtures::manual_pdf(), "wm.pdf");
    e.ingest.run_until_idle().unwrap();
    let mut conn = e.db.connect().unwrap();
    // The manual's page 2 table: code | "meaning – remedy".
    let cards = e.cards(doc);
    let got: Vec<_> = cards
        .iter()
        .map(|c| {
            (
                c.page_no,
                c.code.as_str(),
                c.meaning.as_str(),
                c.remedy.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (Some(2), "E01", "Wasserzulauf gestört", "Wasserhahn öffnen"),
            (Some(2), "E24", "Pumpe blockiert", "Flusensieb reinigen"),
            (Some(2), "F05", "Türverriegelung defekt", ""),
            (Some(2), "H32", "Heizung prüfen", ""),
        ]
    );
    // An upgrade from a build without cards: no cards, no rules version.
    conn.execute("DELETE FROM code_cards", []).unwrap();
    settings::delete(&conn, settings::CODE_CARD_RULES_VERSION).unwrap();
    assert_eq!(pipeline::refresh_code_rules(&mut conn).unwrap().1, Some(3));
    assert_eq!(e.cards(doc).len(), 4);
    // Done once per rules version.
    assert_eq!(pipeline::refresh_code_rules(&mut conn).unwrap().1, None);
}

/// The startup refresh commits per document and writes the rules
/// version only at the end, so an interrupted run keeps the documents done
/// and repeats the rest on the next start.
#[test]
fn card_refresh_commits_per_document() {
    if !pdfium_or_skip("card_refresh_commits_per_document") {
        return;
    }
    let e = env(&["en", "de"]);
    let manual = e.add(&fixtures::manual_pdf(), "wm.pdf");
    let other = e.add(&fixtures::numbered_pdf(2), "n.pdf");
    e.ingest.run_until_idle().unwrap();
    let mut conn = e.db.connect().unwrap();
    conn.execute("DELETE FROM code_cards", []).unwrap();
    settings::delete(&conn, settings::CODE_CARD_RULES_VERSION).unwrap();
    // A stale suggestion on the second document, whose removal fails once.
    code_cards::set_extracted(
        &conn,
        other,
        1,
        &[code_cards::ExtractedCard {
            code: "E9".into(),
            meaning: "stale".into(),
            remedy: String::new(),
        }],
    )
    .unwrap();
    conn.execute_batch(&format!(
        "CREATE TEMP TRIGGER fail BEFORE DELETE ON code_cards
           WHEN OLD.document_id = {other} BEGIN SELECT RAISE(ABORT, 'interrupted'); END;"
    ))
    .unwrap();
    assert!(pipeline::refresh_code_rules(&mut conn).is_err());
    assert_eq!(e.cards(manual).len(), 4, "the first document was committed");
    assert_eq!(
        settings::get::<u32>(&conn, settings::CODE_CARD_RULES_VERSION).unwrap(),
        None
    );
    conn.execute_batch("DROP TRIGGER temp.fail").unwrap();
    assert_eq!(pipeline::refresh_code_rules(&mut conn).unwrap().1, Some(5));
    assert_eq!(e.cards(manual).len(), 4);
    assert!(e.cards(other).is_empty());
    assert!(
        settings::get::<u32>(&conn, settings::CODE_CARD_RULES_VERSION)
            .unwrap()
            .is_some()
    );
}

/// Display codes (`dE`, `UE`, `4C`, `L`), two-part (`F5 E1`) and dotted
/// (`F.28`) codes in an error-code table of a generated PDF become cards
/// and page codes under the keys a lookup uses; a legend of
/// letters on a page that does not speak of codes does not.
#[test]
fn display_two_part_and_dotted_codes_reach_cards_and_page_codes() {
    if !pdfium_or_skip("display_two_part_and_dotted_codes_reach_cards_and_page_codes") {
        return;
    }
    use manualhive_ingest::pdfwrite::{Document, Page};
    let rows = [
        ("dE", "The door is not closed. Close the door."),
        ("UE", "The load is out of balance. Redistribute it."),
        ("4C", "Water supply problem. Open the tap."),
        ("L", "The child lock is on. Hold the key."),
        ("F5 E1", "The door is not locked. Close it firmly."),
        ("F.28", "No ignition. Check the gas valve."),
    ];
    let mut table = Page::a4().heading(72.0, 770.0, 20.0, "Error messages");
    for (i, (code, text)) in rows.iter().enumerate() {
        let y = 730.0 - 20.0 * i as f32;
        table = table.text(72.0, y, 11.0, code).text(130.0, y, 11.0, text);
    }
    let mut legend = Page::a4().heading(72.0, 770.0, 20.0, "Overview of the appliance");
    for (i, (letter, part)) in [
        ("A", "Worktop"),
        ("B", "Upper basket"),
        ("C", "Rating plate"),
    ]
    .iter()
    .enumerate()
    {
        let y = 730.0 - 20.0 * i as f32;
        legend = legend
            .text(72.0, y, 11.0, letter)
            .text(130.0, y, 11.0, part);
    }
    let pdf = Document {
        pages: vec![table, legend],
        ..Default::default()
    }
    .to_bytes();
    let e = env(&["en"]);
    let doc = e.add(&pdf, "washer.pdf");
    e.ingest.run_until_idle().unwrap();
    let cards = e.cards(doc);
    let mut got: Vec<(i64, String, String)> = cards
        .iter()
        .map(|c| (c.page_no.unwrap(), c.code.clone(), c.code_key.clone()))
        .collect();
    got.sort();
    let mut want: Vec<(i64, String, String)> = [
        ("dE", "DE"),
        ("UE", "UE"),
        ("4C", "4C"),
        ("L", "L"),
        ("F5 E1", "F5E1"),
        ("F.28", "F28"),
    ]
    .iter()
    .map(|(c, k)| (1, (*c).to_owned(), (*k).to_owned()))
    .collect();
    want.sort();
    assert_eq!(got, want);
    let conn = e.db.connect().unwrap();
    let page = |n| manualhive_db::pages::get(&conn, doc, n).unwrap();
    let keys: Vec<String> = manualhive_db::pages::codes(&conn, page(1).id)
        .unwrap()
        .into_iter()
        .map(|c| c.normalized)
        .collect();
    for k in ["DE", "UE", "4C", "L", "F5E1", "F5", "E1", "F28"] {
        assert!(keys.contains(&k.to_owned()), "{k} in {keys:?}");
    }
    assert!(
        manualhive_db::pages::codes(&conn, page(2).id)
            .unwrap()
            .is_empty()
    );
}

/// One startup pass re-extracts page codes and suggestions and
/// recomputes the keys of existing cards, so a user card stored under the
/// earlier rules (`F05-E01` keyed `F05E01`) is found as `F5E1` again.
#[test]
fn rules_change_rekeys_cards_in_the_same_startup_pass() {
    if !pdfium_or_skip("rules_change_rekeys_cards_in_the_same_startup_pass") {
        return;
    }
    let e = env(&["en", "de"]);
    let doc = e.add(&fixtures::manual_pdf(), "wm.pdf");
    e.ingest.run_until_idle().unwrap();
    let mut conn = e.db.connect().unwrap();
    let dev = manualhive_db::devices::create(
        &conn,
        1,
        &manualhive_db::devices::DeviceInput {
            name: "Washer".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    documents::link(&conn, dev, doc).unwrap();
    let user = code_cards::create(
        &conn,
        dev,
        &code_cards::CardInput {
            code: "F05-E01".into(),
            meaning: "Door".into(),
            remedy: String::new(),
            document_id: None,
            page_no: None,
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE code_cards SET code_key = 'F05E01' WHERE id = ?1",
        [user.id],
    )
    .unwrap();
    settings::set(&conn, settings::CODE_RULES_VERSION, &3u32).unwrap();
    settings::set(&conn, settings::CODE_CARD_RULES_VERSION, &4u32).unwrap();
    let before = e.cards(doc).len();

    let (codes, cards) = pipeline::refresh_code_rules(&mut conn).unwrap();
    assert!(codes.is_some() && cards.is_some());
    assert_eq!(codes, cards, "one pass visits each page once for both");
    assert_eq!(code_cards::get(&conn, user.id).unwrap().code_key, "F5E1");
    let key = manualhive_core::lookup_code_key("F5E1").unwrap();
    assert!(
        code_cards::visible_by_key(&conn, &key)
            .unwrap()
            .iter()
            .any(|(_, c)| c.id == user.id)
    );
    assert_eq!(e.cards(doc).len(), before);
    assert_eq!(
        settings::get::<u32>(&conn, settings::CODE_RULES_VERSION).unwrap(),
        Some(manualhive_core::CODE_RULES_VERSION)
    );
    assert_eq!(
        pipeline::refresh_code_rules(&mut conn).unwrap(),
        (None, None)
    );
}

/// A rule change that changes the key of a kept extracted card
/// (`CO` was keyed `C0` before display codes) re-keys the card before the
/// page's suggestions are re-extracted, so no duplicate suggestion of the
/// same code appears next to a confirmed or edited card. A card whose code
/// the user changed keeps the identity of the code it was found as.
#[test]
fn rules_change_keeps_kept_cards_without_duplicate_suggestions() {
    if !pdfium_or_skip("rules_change_keeps_kept_cards_without_duplicate_suggestions") {
        return;
    }
    let e = env(&["en", "de"]);
    let doc = e.add(&fixtures::manual_pdf(), "wm.pdf");
    e.ingest.run_until_idle().unwrap();
    let mut conn = e.db.connect().unwrap();
    // Three extracted cards of one page with different keys.
    let cards = e.cards(doc);
    let (page, mut on_page) = cards
        .iter()
        .filter_map(|c| c.page_no)
        .map(|p| {
            let mut seen = std::collections::HashSet::new();
            let v: Vec<_> = cards
                .iter()
                .filter(|c| c.page_no == Some(p) && seen.insert(c.code_key.clone()))
                .cloned()
                .collect();
            (p, v)
        })
        .find(|(_, v)| v.len() >= 3)
        .expect("a page with three cards");
    on_page.truncate(3);
    let (confirmed, edited, recoded) = (&on_page[0], &on_page[1], &on_page[2]);
    let update = |id, u: CardUpdate| code_cards::update(&conn, id, &u).unwrap();
    update(
        confirmed.id,
        CardUpdate {
            status: Some(CardStatus::Confirmed),
            ..Default::default()
        },
    );
    update(
        edited.id,
        CardUpdate {
            meaning: Some("Checked by hand".into()),
            ..Default::default()
        },
    );
    update(
        recoded.id,
        CardUpdate {
            code: Some("E987".into()),
            ..Default::default()
        },
    );
    // The library as the earlier rules stored it: the two cards whose code
    // is unchanged were keyed differently (code_key and source_key alike).
    for c in [confirmed, edited] {
        let old = format!("{}0", c.code_key);
        conn.execute(
            "UPDATE code_cards SET code_key = ?2, source_key = ?2 WHERE id = ?1",
            (c.id, &old),
        )
        .unwrap();
    }
    // The card whose code was changed by hand was found under an old key
    // too: its identity must come from the text it was found
    // as, not from that old key.
    conn.execute(
        "UPDATE code_cards SET source_key = ?2 WHERE id = ?1",
        (recoded.id, format!("{}0", recoded.code_key)),
    )
    .unwrap();
    settings::set(&conn, settings::CODE_RULES_VERSION, &3u32).unwrap();
    settings::set(&conn, settings::CODE_CARD_RULES_VERSION, &4u32).unwrap();
    let before = e.cards(doc).len();

    pipeline::refresh_code_rules(&mut conn).unwrap();

    let after = e.cards(doc);
    assert_eq!(after.len(), before, "no duplicate suggestions");
    for (c, shown) in [(confirmed, 1), (edited, 1), (recoded, 0)] {
        let key = manualhive_core::card_code_key(&c.code);
        let same: Vec<_> = after
            .iter()
            .filter(|a| a.page_no == Some(page) && a.code_key == key)
            .collect();
        assert_eq!(same.len(), shown, "{} on page {page}: {same:?}", c.code);
        let source: String = conn
            .query_row(
                "SELECT source_key FROM code_cards WHERE id = ?1",
                [c.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(source, key, "identity of {}", c.code);
    }
    assert_eq!(code_cards::get(&conn, recoded.id).unwrap().code, "E987");
    assert_eq!(
        pipeline::refresh_code_rules(&mut conn).unwrap(),
        (None, None)
    );
}
