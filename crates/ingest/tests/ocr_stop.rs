//! Stopping the pipeline while tesseract runs: the OCR
//! job goes back to the queue without being charged an attempt, however
//! often it happens, and the queue keeps its invariant that a queued job
//! always has an attempt left. Uses a fake, hanging tesseract (installed
//! for this test binary only) and real PDFium; skips without PDFium unless
//! MANUALHIVE_REQUIRE_PDFIUM=1.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use manualhive_core::store::path_for;
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::{Database, jobs, settings};
use manualhive_ingest::pipeline::{self, IngestConfig};
use manualhive_ingest::{Ingest, fixtures, ocr, pdf};
use sha2::{Digest, Sha256};

fn count(conn: &manualhive_db::rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn stopping_during_ocr_never_charges_the_page() {
    if !pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED stopping_during_ocr_never_charges_the_page: PDFium not found");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // The fake tesseract records each run, then hangs until killed.
    let runs = dir.path().join("runs.txt");
    let script = dir.path().join("fake-tesseract");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho run >> '{}'\nexec sleep 60\n",
            runs.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ocr::use_tesseract(ocr::Tesseract {
        path: script,
        languages: vec!["eng".into()],
    }));

    let db = Database::open_in_dir(dir.path()).unwrap();
    let conn = db.connect().unwrap();
    settings::set(&conn, settings::LANGUAGES, &["en"]).unwrap();
    let cfg = IngestConfig {
        store_dir: dir.path().join("store"),
        derived_dir: dir.path().join("derived"),
        cache_dir: dir.path().join("cache"),
        workers: 1,
        max_pages: 5000,
        batch: 16,
        ocr_timeout: Duration::from_secs(120),
    };

    // A one-page scanned PDF: its page needs OCR.
    let bytes = fixtures::scan(&fixtures::ocr_document().to_bytes(), 0, 150.0).unwrap();
    let sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = path_for(&cfg.store_dir, &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (doc, _) = documents::insert_or_get(
        &conn,
        &NewDocument {
            space_id: 1,
            sha256: sha,
            size: bytes.len() as i64,
            mime: "application/pdf".into(),
            original_filename: "scan.pdf".into(),
            title: None,
            doc_type: manualhive_core::DocType::Other,
            provenance: Provenance::default(),
        },
    )
    .unwrap();
    pipeline::enqueue_document(&conn, doc.id).unwrap();

    let ocr_job = || {
        conn.query_row(
            "SELECT attempts, max_attempts, state FROM jobs WHERE kind = 'ocr'",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .unwrap()
    };
    let invariant = || {
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM jobs WHERE state = 'queued' AND attempts >= max_attempts"
            ),
            0,
            "a queued job always has an attempt left"
        );
    };

    // More clean stops than the job has attempts.
    for round in 1..=5usize {
        // A fresh pipeline per round, as after a restart.
        let ingest = Ingest::new(db.clone(), cfg.clone());
        let r = ingest.recover().unwrap();
        assert_eq!((r.requeued, r.failed), (0, 0), "round {round}");
        let worker = {
            let ingest = std::sync::Arc::clone(&ingest);
            std::thread::spawn(move || ingest.run_until_idle())
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::fs::read_to_string(&runs).map_or(0, |s| s.lines().count()) < round {
            assert!(
                Instant::now() < deadline,
                "round {round}: OCR did not start"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let (attempts, _, state) = ocr_job();
        assert_eq!((attempts, state.as_str()), (1, "running"), "round {round}");
        let t = Instant::now();
        ingest.stop();
        worker.join().unwrap().unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "tesseract was killed"
        );
        let (attempts, max, state) = ocr_job();
        assert_eq!(
            (attempts, state.as_str()),
            (0, "queued"),
            "round {round}: the stop was not charged"
        );
        assert_eq!(max, 3);
        invariant();
        assert_eq!(
            count(&conn, "SELECT count(*) FROM jobs WHERE state = 'running'"),
            0
        );
    }

    // A crash after all those stops is the job's first charged attempt:
    // recovery queues it again instead of failing the page.
    let job = jobs::claim(&conn, 1).unwrap().remove(0);
    assert_eq!(job.kind, "ocr");
    assert!(jobs::start(&conn, job.id).unwrap());
    let r = Ingest::new(db.clone(), cfg.clone()).recover().unwrap();
    assert_eq!((r.requeued, r.failed), (1, 0));
    assert_eq!(ocr_job(), (1, 3, "queued".to_string()));
    invariant();
    let doc = documents::get(&conn, doc.id).unwrap();
    assert_eq!(doc.error, None);
}
