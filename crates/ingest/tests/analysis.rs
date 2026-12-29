//! OCR, language detection and code extraction against real PDFium,
//! the real `tesseract` CLI, a real SQLite file and PDFs generated in the
//! tests. Skips (with a message) when PDFium or tesseract is missing, unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 / MANUALHIVE_REQUIRE_TESSERACT=1 (set in CI).

use std::sync::Arc;
use std::time::{Duration, Instant};

use manualhive_core::store::path_for;
use manualhive_core::{DocStatus, extract_codes, normalize_code};
use manualhive_db::Database;
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::{pages, settings};
use manualhive_ingest::pdfwrite::{Document, Page};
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
    fn add(&self, bytes: &[u8], mime: &str, name: &str) -> i64 {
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
                mime: mime.into(),
                original_filename: name.into(),
                title: None,
                doc_type: manualhive_core::DocType::Other,
                provenance: Provenance::default(),
            },
        )
        .unwrap();
        pipeline::enqueue_document(&conn, doc.id).unwrap();
        doc.id
    }

    fn page(&self, doc: i64, page_no: i64) -> pages::Page {
        pages::get(&self.db.connect().unwrap(), doc, page_no).unwrap()
    }

    fn codes(&self, doc: i64, page_no: i64) -> Vec<pages::Code> {
        let id = self.page(doc, page_no).id;
        pages::codes(&self.db.connect().unwrap(), id).unwrap()
    }
}

#[test]
fn codes_in_the_fixture_text_follow_the_documented_rules() {
    let raw: Vec<String> = extract_codes(fixtures::CODES_TEXT)
        .into_iter()
        .map(|c| c.raw)
        .collect();
    assert_eq!(raw, fixtures::CODES_IN_TEXT);
    assert_eq!(normalize_code("F-05"), normalize_code("FOS"));
    assert_eq!(normalize_code("FOS"), normalize_code("F05"));
    // The canonical key drops leading zeros of the number part.
    assert_eq!(normalize_code("F05"), "F5");
}

#[test]
fn a_scanned_page_becomes_text_with_word_boxes_and_codes() {
    if !tesseract_or_skip("a_scanned_page_becomes_text_with_word_boxes_and_codes") {
        return;
    }
    let e = env(&["en", "de"]);
    let text_pdf = fixtures::ocr_document().to_bytes();
    let scanned = fixtures::scan(&text_pdf, 0, 200.0).unwrap();
    let id = e.add(&scanned, "application/pdf", "scan.pdf");
    e.ingest.run_until_idle().unwrap();

    let doc = documents::get(&e.db.connect().unwrap(), id).unwrap();
    assert_eq!(doc.status, DocStatus::Ready, "{:?}", doc.error);
    assert_eq!(doc.error, None);
    let page = e.page(id, 1);
    assert!(!page.has_text_layer);
    assert!(page.ocr);
    for word in ["Error", "drain", "blocked", "pump", "filter"] {
        assert!(page.text.contains(word), "{word} in {:?}", page.text);
    }
    // The code is found (OCR may read F05 as FO5/F0S: same key).
    let codes = e.codes(id, 1);
    assert!(
        codes.iter().any(|c| c.normalized == "F5"),
        "{codes:?} in {:?}",
        page.text
    );
    assert_eq!(page.lang.as_deref(), Some("en"));

    // Word boxes in the PDFium format: normalized, top-left origin, where
    // the sentence was printed.
    let (x, baseline, size) = fixtures::OCR_SENTENCE_AT;
    let error = page
        .words
        .iter()
        .find(|w| w.text == "Error")
        .expect("word box for Error");
    assert!((error.x - x / 595.0).abs() < 0.02, "{error:?}");
    let top = 1.0 - baseline / 842.0; // baseline as a fraction from the top
    assert!(
        error.y < top && error.y > top - 1.2 * size / 842.0,
        "{error:?}"
    );
    assert!((error.h - 0.75 * size / 842.0).abs() < 0.01, "{error:?}");
    let blocked = page.words.iter().find(|w| w.text == "blocked").unwrap();
    assert!(blocked.x > error.x + error.w, "same line, further right");
    assert!((blocked.y - error.y).abs() < 0.01);
    for w in &page.words {
        assert!(w.x >= 0.0 && w.y >= 0.0 && w.x + w.w <= 1.0 && w.y + w.h <= 1.0);
        assert!(w.w > 0.0 && w.h > 0.0, "{w:?}");
    }
}

#[test]
fn pages_with_a_text_layer_are_not_ocrd() {
    if !pdfium_or_skip("pages_with_a_text_layer_are_not_ocrd") {
        return;
    }
    let e = env(&["en"]);
    let id = e.add(
        &fixtures::ocr_document().to_bytes(),
        "application/pdf",
        "t.pdf",
    );
    e.ingest.run_until_idle().unwrap();
    let page = e.page(id, 1);
    assert!(page.has_text_layer);
    assert!(!page.ocr);
    assert!(page.text.contains(fixtures::OCR_SENTENCE), "{}", page.text);
    let codes = e.codes(id, 1);
    assert_eq!(
        codes,
        vec![pages::Code {
            raw: "F05".into(),
            normalized: "F5".into()
        }]
    );
}

#[test]
fn language_map_of_a_de_en_fr_fixture_is_correct_per_page() {
    if !pdfium_or_skip("language_map_of_a_de_en_fr_fixture_is_correct_per_page") {
        return;
    }
    let e = env(&["de", "en", "fr"]);
    let id = e.add(&fixtures::languages_pdf(), "application/pdf", "lang.pdf");
    e.ingest.run_until_idle().unwrap();
    let pages = pages::list(&e.db.connect().unwrap(), id).unwrap();
    let got: Vec<Option<&str>> = pages.iter().map(|p| p.lang.as_deref()).collect();
    assert_eq!(got, fixtures::LANGUAGES_MAP);

    // The classic three-page manual: EN, DE, FR.
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "manual.pdf");
    e.ingest.run_until_idle().unwrap();
    let pages = pages::list(&e.db.connect().unwrap(), id).unwrap();
    let got: Vec<Option<&str>> = pages.iter().map(|p| p.lang.as_deref()).collect();
    assert_eq!(got, [Some("en"), Some("de"), Some("fr")]);
}

#[test]
fn codes_are_stored_per_page_and_ordinary_words_are_not() {
    if !pdfium_or_skip("codes_are_stored_per_page_and_ordinary_words_are_not") {
        return;
    }
    let e = env(&["de", "en", "fr"]);
    let id = e.add(&fixtures::languages_pdf(), "application/pdf", "lang.pdf");
    e.ingest.run_until_idle().unwrap();
    let norm = |page_no| -> Vec<String> {
        e.codes(id, page_no)
            .into_iter()
            .map(|c| c.normalized)
            .collect()
    };
    assert_eq!(norm(1), ["E2"], "A4 paper is not a code");
    assert_eq!(norm(2), ["E24", "ERR5"]);
    assert_eq!(norm(3), ["E24"]);
    assert_eq!(norm(4), ["F3"]);
    assert!(norm(5).is_empty() && norm(6).is_empty());
    let raw: Vec<String> = e.codes(id, 2).into_iter().map(|c| c.raw).collect();
    assert_eq!(raw, ["E24", "Err 5"]);

    // The manual's error table.
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "manual.pdf");
    e.ingest.run_until_idle().unwrap();
    let want: Vec<String> = fixtures::MANUAL_CODES
        .iter()
        .map(|(c, _)| normalize_code(c))
        .collect();
    let got: Vec<String> = e.codes(id, 2).into_iter().map(|c| c.normalized).collect();
    assert_eq!(got, want);
    assert_eq!(got, ["E1", "E24", "F5", "H32"]);
}

#[test]
fn a_tesseract_run_over_its_timeout_is_killed_and_the_page_fails() {
    if !tesseract_or_skip("a_tesseract_run_over_its_timeout_is_killed_and_the_page_fails") {
        return;
    }
    let e = env_with(16, Duration::from_millis(1), &["en"]);
    let scanned = fixtures::scan(&fixtures::ocr_document().to_bytes(), 0, 200.0).unwrap();
    let id = e.add(&scanned, "application/pdf", "scan.pdf");
    let start = Instant::now();
    e.ingest.run_until_idle().unwrap();
    assert!(start.elapsed() < Duration::from_secs(30));
    let doc = documents::get(&e.db.connect().unwrap(), id).unwrap();
    assert_eq!(doc.status, DocStatus::Ready);
    let err = doc.error.unwrap_or_default();
    assert!(err.contains("timed out"), "{err}");
    let page = e.page(id, 1);
    assert!(!page.ocr && page.text.trim().is_empty());
}

/// A page with lots of text, so that extracting it takes a while.
fn heavy_pdf(pages: usize) -> Vec<u8> {
    let line = "Lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor";
    Document {
        pages: (0..pages)
            .map(|_| {
                (0..70).fold(Page::a4(), |p, i| {
                    p.text(20.0, 820.0 - 11.5 * i as f32, 7.0, line).text(
                        300.0,
                        820.0 - 11.5 * i as f32,
                        7.0,
                        line,
                    )
                })
            })
            .collect(),
        ..Default::default()
    }
    .to_bytes()
}

#[test]
fn on_demand_thumbnails_do_not_wait_for_a_whole_batch() {
    if !pdfium_or_skip("on_demand_thumbnails_do_not_wait_for_a_whole_batch") {
        return;
    }
    const PAGES: i64 = 48;
    let e = env_with(PAGES as usize, Duration::from_secs(120), &["en"]);
    let id = e.add(&heavy_pdf(PAGES as usize), "application/pdf", "heavy.pdf");
    // Prepare only (one document-level job), then run the page batch in a
    // worker thread.
    assert!(e.ingest.run_once().unwrap());
    let ingest = Arc::clone(&e.ingest);
    let worker = std::thread::spawn(move || ingest.run_once().unwrap());
    let conn = e.db.connect().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while pages::count(&conn, id).unwrap() < 2 {
        assert!(Instant::now() < deadline, "the batch did not start");
        std::thread::sleep(Duration::from_millis(1));
    }
    let doc = documents::get(&conn, id).unwrap();
    let t = Instant::now();
    let thumb = e.ingest.thumbnail(&doc, PAGES).unwrap();
    let waited = t.elapsed();
    let done = pages::count(&conn, id).unwrap();
    assert!(thumb.is_file());
    worker.join().unwrap();
    assert_eq!(pages::count(&conn, id).unwrap(), PAGES);
    assert!(
        done < PAGES,
        "the thumbnail had to wait for the whole batch ({waited:?})"
    );
}

#[test]
fn codes_stored_under_older_rules_are_re_extracted_at_startup() {
    let e = env(&["en"]);
    let conn = e.db.connect().unwrap();
    let (doc, _) = documents::insert_or_get(
        &conn,
        &NewDocument {
            space_id: 1,
            sha256: "ab".repeat(32),
            size: 1,
            mime: "application/pdf".into(),
            original_filename: "old.pdf".into(),
            title: None,
            doc_type: manualhive_core::DocType::Other,
            provenance: Provenance::default(),
        },
    )
    .unwrap();
    let page_id = pages::upsert(
        &conn,
        doc.id,
        &pages::PageInput {
            page_no: 1,
            text: "Error 5: pump. E05 = no water. M6 x 20 screw.".into(),
            words: vec![],
            lang: Some("en".into()),
            has_text_layer: true,
            ocr: false,
            width_pt: None,
            height_pt: None,
        },
    )
    .unwrap();
    // What rules version 1 (no setting) stored: zero-padded keys,
    // no code for "Error 5", a screw size as a code.
    let old = |raw: &str, normalized: &str| pages::Code {
        raw: raw.into(),
        normalized: normalized.into(),
    };
    pages::set_codes(&conn, page_id, &[old("E05", "E05"), old("M6", "M6")]).unwrap();

    e.ingest.recover().unwrap();
    assert_eq!(
        pages::codes(&conn, page_id).unwrap(),
        [old("Error 5", "ERR5"), old("E05", "E5")]
    );
    let v: Option<u32> = settings::get(&conn, settings::CODE_RULES_VERSION).unwrap();
    assert_eq!(v, Some(manualhive_core::CODE_RULES_VERSION));
    assert_eq!(pages::find_code(&conn, "E5").unwrap(), [(doc.id, 1)]);

    // Current codes are left alone at the next start.
    let mut conn2 = e.db.connect().unwrap();
    assert_eq!(pipeline::refresh_code_rules(&mut conn2).unwrap().0, None);
}

/// On a database without pages only the rules version is written (nothing
/// is "re-extracted").
#[test]
fn code_refresh_on_an_empty_library_only_writes_the_setting() {
    let e = env(&["en"]);
    let mut conn = e.db.connect().unwrap();
    settings::delete(&conn, settings::CODE_RULES_VERSION).unwrap();
    assert_eq!(pipeline::refresh_code_rules(&mut conn).unwrap().0, None);
    let v: Option<u32> = settings::get(&conn, settings::CODE_RULES_VERSION).unwrap();
    assert_eq!(v, Some(manualhive_core::CODE_RULES_VERSION));
}

/// Regression: a failing code refresh must not keep
/// interrupted jobs `running`.
#[test]
fn recovery_requeues_interrupted_jobs_even_when_the_code_refresh_fails() {
    let e = env(&["en"]);
    let conn = e.db.connect().unwrap();
    let id = e.add(b"%PDF-1.4 not really", "application/pdf", "x.pdf");
    let claimed = manualhive_db::jobs::claim(&conn, 1).unwrap();
    assert!(manualhive_db::jobs::start(&conn, claimed[0].id).unwrap());
    // An unreadable rules version makes the refresh fail.
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, '\"garbage\"')",
        [settings::CODE_RULES_VERSION],
    )
    .unwrap();
    let mut c2 = e.db.connect().unwrap();
    assert!(pipeline::refresh_code_rules(&mut c2).is_err());
    let r = e.ingest.recover().unwrap();
    assert_eq!((r.requeued, r.failed), (1, 0));
    let running: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = 'running'",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(running, 0);
}
