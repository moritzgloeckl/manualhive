//! Ingest pipeline against real PDFium, a real SQLite file and PDFs/images
//! generated in the tests. Skips (with a message) when PDFium is not
//! installed, unless MANUALHIVE_REQUIRE_PDFIUM=1 (set in CI).

use std::sync::Arc;
use std::time::{Duration, Instant};

use image::ImageFormat;
use manualhive_core::DocStatus;
use manualhive_core::store::path_for;
use manualhive_db::Database;
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::jobs;
use manualhive_db::pages;
use manualhive_ingest::pipeline::{self, IngestConfig, derived_pdf_path, thumb_path};
use manualhive_ingest::{Ingest, fixtures, pdf};
use sha2::{Digest, Sha256};

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!(
        "SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh or set MANUALHIVE_PDFIUM)"
    );
    false
}

struct Env {
    dir: tempfile::TempDir,
    db: Database,
    ingest: Arc<Ingest>,
}

fn config(dir: &std::path::Path, max_pages: usize, batch: usize) -> IngestConfig {
    IngestConfig {
        store_dir: dir.join("store"),
        derived_dir: dir.join("derived"),
        cache_dir: dir.join("cache"),
        workers: 2,
        max_pages,
        batch,
        ocr_timeout: Duration::from_secs(120),
    }
}

fn env_with(max_pages: usize, batch: usize) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let ingest = Ingest::new(db.clone(), config(dir.path(), max_pages, batch));
    Env { dir, db, ingest }
}

fn env() -> Env {
    env_with(5000, 16)
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Env {
    /// Stores `bytes` like an upload does and queues processing.
    fn add(&self, bytes: &[u8], mime: &str, name: &str) -> i64 {
        let sha = hex(bytes);
        let path = path_for(&self.dir.path().join("store"), &sha).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let conn = self.db.connect().unwrap();
        let (doc, created) = documents::insert_or_get(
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
        assert!(created);
        assert!(pipeline::enqueue_document(&conn, doc.id).unwrap());
        doc.id
    }

    fn doc(&self, id: i64) -> documents::Document {
        documents::get(&self.db.connect().unwrap(), id).unwrap()
    }
}

#[test]
fn extracts_text_word_boxes_metadata_and_bookmarks() {
    if !pdfium_or_skip("extracts_text_word_boxes_metadata_and_bookmarks") {
        return;
    }
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(fixtures::manual_pdf()).unwrap();
    assert_eq!(doc.page_count(), fixtures::MANUAL_PAGES);
    assert_eq!(doc.metadata()["Title"], fixtures::MANUAL_TITLE);

    let toc = doc.toc();
    let got: Vec<(i64, &str, Option<i64>)> = toc
        .iter()
        .map(|t| (t.level, t.title.as_str(), t.page_no))
        .collect();
    let want: Vec<(i64, &str, Option<i64>)> = fixtures::MANUAL_TOC
        .iter()
        .map(|&(l, t, p)| (l as i64, t, Some(p as i64)))
        .collect();
    assert_eq!(got, want);

    let p2 = doc.extract_page(1).unwrap();
    assert_eq!(p2.page_no, 2);
    assert!(p2.has_text_layer);
    assert!(p2.text.contains("Pumpe blockiert"), "{}", p2.text);
    assert!(p2.text.contains("gestört"), "umlauts survive: {}", p2.text);
    assert_eq!(p2.width_pt, Some(595.0));
    assert_eq!(p2.height_pt, Some(842.0));
    for w in &p2.words {
        assert!(
            w.x >= 0.0 && w.y >= 0.0 && w.x + w.w <= 1.0 && w.y + w.h <= 1.0,
            "{w:?}"
        );
        assert!(w.w > 0.0 && w.h > 0.0, "{w:?}");
    }
    // "E24" is the second table row: baseline y = 660 pt, x = 72 pt.
    let e24 = p2.words.iter().find(|w| w.text == "E24").expect("E24 word");
    assert!((e24.x - 72.0 / 595.0).abs() < 0.01, "{e24:?}");
    let top = 1.0 - 660.0 / 842.0; // baseline as a fraction from the top
    assert!(e24.y < top && e24.y + e24.h > top - 0.02, "{e24:?}");
    assert!(e24.h < 0.03);
    // Words of one row line up.
    let pumpe = p2.words.iter().find(|w| w.text == "Pumpe").unwrap();
    assert!((pumpe.y - e24.y).abs() < 0.005);
    assert!(pumpe.x > e24.x + e24.w);

    let p3 = doc.extract_page(2).unwrap();
    assert!(p3.text.contains("sécurité"), "{}", p3.text);
    assert!(p3.words.iter().any(|w| w.text == "Débranchez"));
}

#[test]
fn word_boxes_follow_page_rotation() {
    if !pdfium_or_skip("word_boxes_follow_page_rotation") {
        return;
    }
    let doc = pdf::engine()
        .unwrap()
        .open_bytes(fixtures::rotated_pdf())
        .unwrap();
    let page = doc.extract_page(0).unwrap();
    // Displayed rotated by 90°: landscape.
    assert_eq!(page.width_pt, Some(842.0));
    assert_eq!(page.height_pt, Some(595.0));
    assert!(page.text.contains("Rotated"), "{:?}", page.text);
    let w = page
        .words
        .iter()
        .find(|w| w.text == "Rotated")
        .unwrap_or_else(|| panic!("{:?} {:?}", page.text, page.words));
    // Top-left of the unrotated page ends up top-right; the word runs downwards.
    assert!(w.x > 0.85, "{w:?}");
    assert!(w.y < 0.3, "{w:?}");
    assert!(w.h > w.w, "{w:?}");
}

#[test]
fn generated_three_page_pdf_becomes_a_ready_document() {
    if !pdfium_or_skip("generated_three_page_pdf_becomes_a_ready_document") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "wm1000.pdf");
    assert_eq!(e.doc(id).status, DocStatus::Pending);
    e.ingest.run_until_idle().unwrap();

    let doc = e.doc(id);
    assert_eq!(doc.status, DocStatus::Ready, "{:?}", doc.error);
    assert_eq!(doc.error, None);
    assert_eq!(doc.page_count, Some(3));
    assert_eq!(
        doc.pdf_metadata.as_ref().unwrap()["Title"],
        fixtures::MANUAL_TITLE
    );
    let conn = e.db.connect().unwrap();
    let pages = pages::list(&conn, id).unwrap();
    assert_eq!(pages.len(), 3);
    for p in &pages {
        assert!(!p.text.trim().is_empty());
        assert!(!p.words.is_empty());
        assert!(p.has_text_layer);
    }
    assert!(pages[1].words.iter().any(|w| w.text == "E24"));
    let toc = pages::toc(&conn, id).unwrap();
    assert_eq!(toc.len(), fixtures::MANUAL_TOC.len());
    assert_eq!(toc[3].title, "E-Codes");
    assert_eq!(toc[3].parent_id, Some(toc[2].id));
    assert_eq!(toc[3].page_no, Some(2));

    let status = e.ingest.status(&conn, id).unwrap();
    assert_eq!(status.status, DocStatus::Ready);
    assert_eq!(status.pages, 3);
    let jobs_per_run = 1 + 3 * pipeline::PAGE_STAGES.len() as i64;
    assert_eq!((status.jobs.done, status.jobs.active()), (jobs_per_run, 0));
    assert!(status.pdfium_available);

    // Thumbnails were cached during processing.
    for n in 1..=3 {
        let t = thumb_path(&e.dir.path().join("cache"), &doc.sha256, n).unwrap();
        let img = image::open(&t).unwrap();
        assert_eq!(img.width(), pipeline::THUMB_WIDTH);
        assert_eq!(img.height(), 453); // 320 * 842 / 595
    }
    // The original is untouched.
    let stored = path_for(&e.dir.path().join("store"), &doc.sha256).unwrap();
    assert_eq!(hex(&std::fs::read(stored).unwrap()), doc.sha256);

    // Processing again keeps page rows (same ids) and does not duplicate.
    let ids: Vec<i64> = pages.iter().map(|p| p.id).collect();
    pipeline::enqueue_document(&conn, id).unwrap();
    e.ingest.run_until_idle().unwrap();
    let again = pages::list(&conn, id).unwrap();
    assert_eq!(again.iter().map(|p| p.id).collect::<Vec<_>>(), ids);
    assert_eq!(pages::toc(&conn, id).unwrap().len(), toc.len());
    let status = e.ingest.status(&conn, id).unwrap();
    assert_eq!(
        status.jobs.done, jobs_per_run,
        "finished jobs of the earlier run are cleared"
    );
}

#[test]
fn interrupted_job_resumes_after_restart_without_duplicates() {
    if !pdfium_or_skip("interrupted_job_resumes_after_restart_without_duplicates") {
        return;
    }
    let e = env_with(5000, 1);
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "wm1000.pdf");
    assert!(e.ingest.run_once().unwrap()); // prepare
    assert!(e.ingest.run_once().unwrap()); // page 1
    let conn = e.db.connect().unwrap();
    assert_eq!(pages::count(&conn, id).unwrap(), 1);
    let page1 = pages::get(&conn, id, 1).unwrap().id;
    // A worker claims page 2 and the process dies mid-way.
    let claimed = jobs::claim(&conn, 1).unwrap();
    assert_eq!(claimed[0].page_no, Some(2));
    assert!(jobs::start(&conn, claimed[0].id).unwrap());
    assert_eq!(e.doc(id).status, DocStatus::Processing);
    let Env { dir, db, ingest } = e;
    drop(ingest);

    // "Restart": a new pipeline on the same database.
    let e = Env {
        ingest: Ingest::new(db.clone(), config(dir.path(), 5000, 16)),
        dir,
        db,
    };
    let ingest = &e.ingest;
    let r = ingest.recover().unwrap();
    assert_eq!((r.requeued, r.failed), (1, 0));
    ingest.run_until_idle().unwrap();

    let doc = e.doc(id);
    assert_eq!(doc.status, DocStatus::Ready);
    let pages = pages::list(&conn, id).unwrap();
    assert_eq!(
        pages.iter().map(|p| p.page_no).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(pages[0].id, page1);
    let n: i64 = conn
        .query_row(
            "SELECT count(*) FROM pages WHERE document_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 3);
    let attempts: i64 = conn
        .query_row(
            "SELECT attempts FROM jobs WHERE document_id = ?1 AND page_no = 2",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 2, "the interrupted attempt counts");
}

#[test]
fn a_job_that_keeps_crashing_the_process_is_failed_not_retried_forever() {
    if !pdfium_or_skip("a_job_that_keeps_crashing_the_process_is_failed") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "crash.pdf");
    let conn = e.db.connect().unwrap();
    for _ in 0..3 {
        // claim and start, then "crash" (no completion), then restart
        let claimed = jobs::claim(&conn, 1).unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(jobs::start(&conn, claimed[0].id).unwrap());
        e.ingest.recover().unwrap();
    }
    let doc = e.doc(id);
    assert_eq!(doc.status, DocStatus::Failed);
    assert!(doc.error.unwrap().contains("interrupted 3 times"));
    assert!(!e.ingest.run_once().unwrap());
}

#[test]
fn images_become_one_page_documents_and_originals_stay() {
    if !pdfium_or_skip("images_become_one_page_documents_and_originals_stay") {
        return;
    }
    let e = env();
    let png = fixtures::sample_image_bytes(400, 300, ImageFormat::Png);
    let jpeg = fixtures::sample_image_bytes(300, 500, ImageFormat::Jpeg);
    let webp = fixtures::sample_image_bytes(64, 64, ImageFormat::WebP);
    let tiff = fixtures::sample_image_bytes(64, 32, ImageFormat::Tiff);
    let ids = [
        (e.add(&png, "image/png", "label.png"), png.clone()),
        (e.add(&jpeg, "image/jpeg", "label.jpg"), jpeg.clone()),
        (e.add(&webp, "image/webp", "label.webp"), webp.clone()),
        (e.add(&tiff, "image/tiff", "label.tif"), tiff.clone()),
    ];
    e.ingest.run_until_idle().unwrap();
    let conn = e.db.connect().unwrap();
    for (id, bytes) in &ids {
        let doc = e.doc(*id);
        assert_eq!(doc.status, DocStatus::Ready, "{} {:?}", doc.mime, doc.error);
        assert_eq!(doc.page_count, Some(1));
        let page = pages::get(&conn, *id, 1).unwrap();
        assert!(!page.has_text_layer);
        assert!(page.words.is_empty());
        let derived = derived_pdf_path(&e.dir.path().join("derived"), &doc.sha256).unwrap();
        assert!(std::fs::read(&derived).unwrap().starts_with(b"%PDF-"));
        let stored = path_for(&e.dir.path().join("store"), &doc.sha256).unwrap();
        assert_eq!(&std::fs::read(&stored).unwrap(), bytes, "original kept");
        // The aspect ratio carries over to the page.
        let img = image::load_from_memory(bytes).unwrap();
        let ratio = img.width() as f64 / img.height() as f64;
        let (w, h) = (page.width_pt.unwrap(), page.height_pt.unwrap());
        assert!((w / h - ratio).abs() < 0.01, "{w}x{h} vs {ratio}");
        assert!(e.ingest.thumbnail(&doc, 1).unwrap().is_file());
    }
}

#[test]
fn scanned_fixture_is_an_image_only_page() {
    if !pdfium_or_skip("scanned_fixture_is_an_image_only_page") {
        return;
    }
    let bytes = fixtures::scanned_pdf(150.0).unwrap();
    let doc = pdf::engine().unwrap().open_bytes(bytes).unwrap();
    assert_eq!(doc.page_count(), 1);
    let page = doc.extract_page(0).unwrap();
    assert!(!page.has_text_layer);
    assert!(page.words.is_empty());
    // The rendered scan has ink where the table is.
    let gray = doc.render_gray(0, 72.0).unwrap();
    let dark = gray.pixels().filter(|p| p.0[0] < 128).count();
    assert!(dark > 500, "{dark} dark pixels");
}

#[test]
fn hostile_and_oversized_files_fail_cleanly() {
    if !pdfium_or_skip("hostile_and_oversized_files_fail_cleanly") {
        return;
    }
    let e = env_with(4, 16);
    let garbage = e.add(
        b"%PDF-1.7\nthis is not really a pdf",
        "application/pdf",
        "x.pdf",
    );
    let big = e.add(&fixtures::numbered_pdf(5), "application/pdf", "big.pdf");
    let mut truncated = fixtures::manual_pdf();
    truncated.truncate(truncated.len() / 2);
    let cut = e.add(&truncated, "application/pdf", "cut.pdf");
    let bad_image = e.add(b"\x89PNG\r\n\x1a\nbroken", "image/png", "bad.png");
    let ok = e.add(&fixtures::numbered_pdf(4), "application/pdf", "ok.pdf");
    e.ingest.run_until_idle().unwrap();

    let g = e.doc(garbage);
    assert_eq!(g.status, DocStatus::Failed);
    assert!(g.error.is_some());
    let b = e.doc(big);
    assert_eq!(b.status, DocStatus::Failed);
    assert_eq!(
        b.error.as_deref(),
        Some("the document has 5 pages; at most 4 are supported")
    );
    // PDFium may repair a truncated file or give up; either way it settles.
    assert!(matches!(
        e.doc(cut).status,
        DocStatus::Ready | DocStatus::Failed
    ));
    assert_eq!(e.doc(bad_image).status, DocStatus::Failed);
    let ok = e.doc(ok);
    assert_eq!(ok.status, DocStatus::Ready);
    assert_eq!(ok.page_count, Some(4));
}

#[test]
fn deleting_a_document_mid_processing_is_harmless() {
    if !pdfium_or_skip("deleting_a_document_mid_processing_is_harmless") {
        return;
    }
    let e = env_with(5000, 1);
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "gone.pdf");
    assert!(e.ingest.run_once().unwrap()); // prepare
    let conn = e.db.connect().unwrap();
    documents::delete(&conn, id).unwrap();
    assert!(
        !e.ingest.run_once().unwrap(),
        "the jobs went with the document"
    );
    let sha = hex(&fixtures::manual_pdf());
    e.ingest.remove_derived(&sha).unwrap();
}

#[test]
fn worker_threads_process_new_uploads() {
    if !pdfium_or_skip("worker_threads_process_new_uploads") {
        return;
    }
    let e = env();
    e.ingest.recover().unwrap();
    assert_eq!(e.ingest.start(), 2);
    let id = e.add(&fixtures::manual_pdf(), "application/pdf", "w.pdf");
    let id2 = e.add(&fixtures::numbered_pdf(7), "application/pdf", "n.pdf");
    e.ingest.notify();
    let deadline = Instant::now() + Duration::from_secs(10);
    while (e.doc(id).status != DocStatus::Ready || e.doc(id2).status != DocStatus::Ready)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(e.doc(id).status, DocStatus::Ready);
    assert_eq!(e.doc(id2).page_count, Some(7));
    assert_eq!(e.doc(id2).status, DocStatus::Ready);
    e.ingest.stop();
}

#[test]
fn pending_documents_without_jobs_are_picked_up_at_startup() {
    if !pdfium_or_skip("pending_documents_without_jobs_are_picked_up_at_startup") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::numbered_pdf(2), "application/pdf", "old.pdf");
    // As if uploaded before the pipeline existed: no job.
    e.db.connect()
        .unwrap()
        .execute("DELETE FROM jobs", [])
        .unwrap();
    assert!(!e.ingest.run_once().unwrap());
    e.ingest.recover().unwrap();
    e.ingest.run_until_idle().unwrap();
    assert_eq!(e.doc(id).status, DocStatus::Ready);
}

fn count(conn: &manualhive_db::rusqlite::Connection, sql: &str, id: i64) -> i64 {
    conn.query_row(sql, [id], |r| r.get(0)).unwrap()
}

fn wait_for_pages(e: &Env, id: i64, n: i64) {
    let conn = e.db.connect().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while pages::count(&conn, id).unwrap() < n {
        assert!(Instant::now() < deadline, "no progress");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Regression: stopping must not charge the jobs that workers
/// had claimed but not started, so clean restarts never fail healthy pages.
#[test]
fn graceful_shutdown_hands_back_claimed_jobs_without_charging_them() {
    if !pdfium_or_skip("graceful_shutdown_hands_back_claimed_jobs") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::numbered_pdf(150), "application/pdf", "big.pdf");
    let conn = e.db.connect().unwrap();
    for round in 0..4 {
        e.ingest.recover().unwrap();
        // A fresh pipeline per round, as after a restart.
        let ingest = Ingest::new(e.db.clone(), config(e.dir.path(), 5000, 16));
        ingest.recover().unwrap();
        assert_eq!(ingest.start(), 2);
        ingest.notify();
        wait_for_pages(&e, id, 10 * (round + 1));
        assert!(ingest.shutdown(Duration::from_secs(10)), "workers joined");
        assert_eq!(ingest.running_workers(), 0);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = 'running'",
                id
            ),
            0,
            "nothing left running after a clean stop"
        );
        assert!(
            count(
                &conn,
                "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = 'queued'",
                id
            ) > 0,
            "stopped mid-document"
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = 'queued' AND attempts > 0",
                id
            ),
            0,
            "handed-back jobs are not charged"
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM jobs WHERE document_id = ?1 AND attempts > 1",
                id
            ),
            0
        );
    }
    let r = e.ingest.recover().unwrap();
    assert_eq!((r.requeued, r.failed), (0, 0));
    e.ingest.run_until_idle().unwrap();
    let doc = e.doc(id);
    assert_eq!(doc.status, DocStatus::Ready);
    assert_eq!(doc.error, None);
    assert_eq!(pages::count(&conn, id).unwrap(), 150);
}

/// A crash (no shutdown at all) while workers hold claimed batches charges
/// at most the page each worker was processing; repeated crashes never fail
/// a whole batch of healthy pages.
#[test]
fn repeated_crashes_with_claimed_batches_fail_no_healthy_pages() {
    if !pdfium_or_skip("repeated_crashes_with_claimed_batches") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::numbered_pdf(40), "application/pdf", "crashy.pdf");
    assert!(e.ingest.run_once().unwrap()); // prepare
    let conn = e.db.connect().unwrap();
    for _ in 0..3 {
        // Two workers' batches are claimed; the process dies before (or
        // while) the first one starts its first page.
        let a = jobs::claim(&conn, 16).unwrap();
        let b = jobs::claim(&conn, 16).unwrap();
        assert_eq!((a.len(), b.len()), (16, 16));
        assert!(jobs::start(&conn, a[0].id).unwrap());
        e.ingest.recover().unwrap();
    }
    e.ingest.run_until_idle().unwrap();
    let doc = e.doc(id);
    assert_eq!(doc.status, DocStatus::Ready);
    let failed = jobs::failed_for_document(&conn, id).unwrap();
    assert_eq!(failed.len(), 1, "only the page being processed: {failed:?}");
    assert_eq!(failed[0].page_no, Some(1));
    assert!(
        doc.error
            .unwrap()
            .starts_with("1 page(s) could not be processed (1)")
    );
    assert_eq!(pages::count(&conn, id).unwrap(), 39);
}

/// Deleting a document while workers process it leaves no derived files or
/// thumbnails behind, even ones written after the delete's cleanup ran.
#[test]
fn deleting_a_document_while_workers_run_leaves_no_files() {
    if !pdfium_or_skip("deleting_a_document_while_workers_run_leaves_no_files") {
        return;
    }
    let e = env();
    let pdf = fixtures::numbered_pdf(150);
    let sha = hex(&pdf);
    let id = e.add(&pdf, "application/pdf", "doomed.pdf");
    e.ingest.recover().unwrap();
    assert_eq!(e.ingest.start(), 2);
    e.ingest.notify();
    wait_for_pages(&e, id, 30);
    let thumbs = pipeline::thumb_dir(&e.dir.path().join("cache"), &sha).unwrap();
    assert!(thumbs.is_dir());
    // What DELETE /api/documents/{id} does: row first, then the files.
    documents::delete(&e.db.connect().unwrap(), id).unwrap();
    e.ingest.remove_derived(&sha).unwrap();
    assert!(e.ingest.shutdown(Duration::from_secs(10)));
    assert!(!thumbs.exists(), "late thumbnails were swept");

    // On-demand thumbnails of a document deleted meanwhile are not kept.
    let img = fixtures::sample_image_bytes(200, 100, ImageFormat::Png);
    let img_sha = hex(&img);
    let e2 = env();
    let id2 = e2.add(&img, "image/png", "photo.png");
    let doc2 = e2.doc(id2);
    documents::delete(&e2.db.connect().unwrap(), id2).unwrap();
    assert!(e2.ingest.thumbnail(&doc2, 1).is_err());
    let derived = derived_pdf_path(&e2.dir.path().join("derived"), &img_sha).unwrap();
    assert!(!derived.exists(), "derived PDF swept");
    assert!(
        !pipeline::thumb_dir(&e2.dir.path().join("cache"), &img_sha)
            .unwrap()
            .exists()
    );
}

/// Removing a document's thumbnails while pages are rendered into the same
/// folder never fails: before the fix, the removal could find the folder
/// filled again between emptying and removing it (`DirectoryNotEmpty`), and
/// the delete left the newer files behind.
#[test]
fn removing_thumbnails_while_they_are_written_never_fails() {
    if !pdfium_or_skip("removing_thumbnails_while_they_are_written_never_fails") {
        return;
    }
    let e = env();
    let pdf = fixtures::numbered_pdf(40);
    let sha = hex(&pdf);
    let id = e.add(&pdf, "application/pdf", "busy.pdf");
    let doc = e.doc(id);
    let thumbs = pipeline::thumb_dir(&e.dir.path().join("cache"), &sha).unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    let removals = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..3)
            .map(|w| {
                let (e, doc) = (&e, &doc);
                scope.spawn(move || {
                    for round in 0..4 {
                        for page in 1..=40 {
                            if (page + w + round) % 3 == 0 {
                                // May report the file removed under it; that
                                // is the race being exercised, not a failure.
                                let _ = e.ingest.thumbnail(doc, page);
                            }
                        }
                    }
                })
            })
            .collect();
        let remover = scope.spawn(|| {
            let mut n = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                e.ingest.remove_derived(&sha).unwrap();
                n += 1;
            }
            n
        });
        for w in writers {
            w.join().unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        remover.join().unwrap()
    });
    assert!(removals > 0);
    // Once the document is gone, one more removal leaves nothing behind.
    documents::delete(&e.db.connect().unwrap(), id).unwrap();
    e.ingest.remove_derived(&sha).unwrap();
    assert!(!thumbs.exists());
}

#[test]
fn stop_before_work_releases_the_whole_batch() {
    if !pdfium_or_skip("stop_before_work_releases_the_whole_batch") {
        return;
    }
    let e = env();
    let id = e.add(&fixtures::numbered_pdf(5), "application/pdf", "s.pdf");
    assert!(e.ingest.run_once().unwrap()); // prepare
    e.ingest.stop();
    assert!(
        !e.ingest.run_once().unwrap(),
        "a stopped pipeline claims nothing"
    );
    let conn = e.db.connect().unwrap();
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = 'queued' AND attempts = 0",
            id
        ),
        5
    );
}
