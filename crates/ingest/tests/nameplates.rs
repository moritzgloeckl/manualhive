//! Nameplate OCR on generated nameplate photos with the real
//! `tesseract` CLI and PDFium (to render the text). Skips (with a message)
//! when either is missing, unless MANUALHIVE_REQUIRE_PDFIUM=1 /
//! MANUALHIVE_REQUIRE_TESSERACT=1 (set in CI).

use std::time::Duration;

use manualhive_core::normalize_model;
use manualhive_core::store::path_for;
use manualhive_db::nameplates::{self, DraftStatus, NewDraft};
use manualhive_db::{Database, jobs};
use manualhive_ingest::pipeline::IngestConfig;
use manualhive_ingest::{Ingest, fixtures, nameplate, ocr, pdf};
use sha2::{Digest, Sha256};

fn tools_or_skip(test: &str) -> bool {
    if !pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("{test}: PDFium is required but not found");
        }
        eprintln!("SKIPPED {test}: PDFium not found");
        return false;
    }
    if ocr::tesseract().is_none() {
        if std::env::var("MANUALHIVE_REQUIRE_TESSERACT").as_deref() == Ok("1") {
            panic!("{test}: tesseract is required but not found");
        }
        eprintln!("SKIPPED {test}: tesseract not found");
        return false;
    }
    true
}

#[test]
fn generated_nameplates_are_read() {
    if !tools_or_skip("generated_nameplates_are_read") {
        return;
    }
    let tess = ocr::tesseract().unwrap();
    let langs = tess.lang_arg(&["eng", "deu"]).unwrap();
    let plates = fixtures::nameplates().unwrap();
    assert_eq!(plates.len(), 5);
    let (mut brands, mut models, mut serials) = (0, 0, 0);
    for p in &plates {
        // Stored as the server stores it: upright, re-encoded.
        let stored = nameplate::normalize_photo(&p.jpeg).unwrap();
        let r = nameplate::read(
            tess,
            &stored.jpeg,
            &langs,
            &[],
            Duration::from_secs(60),
            &|| false,
        )
        .unwrap();
        let f = &r.fields;
        eprintln!(
            "{}: rotation {} brand {:?} model {:?} serial {:?} date {:?}\n---\n{}\n---",
            p.name, r.rotation, f.brand, f.model, f.serial, f.production_date, r.text
        );
        brands += usize::from(f.brand.as_deref() == Some(p.brand));
        models += usize::from(
            f.model
                .as_deref()
                .is_some_and(|m| normalize_model(m) == normalize_model(p.model)),
        );
        serials += usize::from(f.serial.as_deref() == Some(p.serial));
        if p.name.starts_with("siemens") {
            assert!(
                matches!(r.rotation, 90 | 270),
                "sideways plate read at {}",
                r.rotation
            );
        }
    }
    assert!(brands >= 4, "brand correct on {brands} of 5");
    assert!(models >= 4, "model correct on {models} of 5");
    assert!(serials >= 4, "serial correct on {serials} of 5");
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn setup() -> (tempfile::TempDir, Database, std::sync::Arc<Ingest>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let ingest = Ingest::new(
        db.clone(),
        IngestConfig {
            store_dir: dir.path().join("store"),
            derived_dir: dir.path().join("derived"),
            cache_dir: dir.path().join("cache"),
            workers: 1,
            max_pages: 100,
            batch: 16,
            ocr_timeout: Duration::from_secs(60),
        },
    );
    (dir, db, ingest)
}

/// Stores a photo like the upload endpoint does and adds its draft.
fn add_draft(dir: &std::path::Path, db: &Database, jpeg: &[u8]) -> i64 {
    let stored = nameplate::normalize_photo(jpeg).unwrap();
    let sha = hex(&stored.jpeg);
    let path = path_for(&dir.join("store"), &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &stored.jpeg).unwrap();
    let conn = db.connect().unwrap();
    let (d, created) = nameplates::insert_or_get(
        &conn,
        &NewDraft {
            space_id: 1,
            sha256: &sha,
            size: stored.jpeg.len() as i64,
            filename: "plate.jpg",
            created_by: None,
        },
    )
    .unwrap();
    assert!(created);
    d.id
}

#[test]
fn the_pipeline_reads_a_draft_and_survives_a_restart() {
    if !tools_or_skip("the_pipeline_reads_a_draft_and_survives_a_restart") {
        return;
    }
    let (dir, db, ingest) = setup();
    let plates = fixtures::nameplates().unwrap();
    let id = add_draft(dir.path(), &db, &plates[0].jpeg);
    // A crash while the job ran: recovery queues it again.
    {
        let conn = db.connect().unwrap();
        let claimed = jobs::claim(&conn, 1).unwrap();
        assert_eq!(claimed[0].nameplate_id, Some(id));
        jobs::start(&conn, claimed[0].id).unwrap();
    }
    let r = ingest.recover().unwrap();
    assert_eq!(r.requeued, 1);
    ingest.run_until_idle().unwrap();
    let d = nameplates::get(&db.connect().unwrap(), id).unwrap();
    assert_eq!(d.status, DraftStatus::Ready, "{d:?}");
    assert_eq!(d.brand.as_deref(), Some("Bosch"));
    assert_eq!(d.model.as_deref(), Some("SMV4HCX48E/01"));
    assert_eq!(d.serial.as_deref(), Some("450123987"));
    assert_eq!(d.production_date.as_deref(), Some("2019-12"));
    assert_eq!(d.name.as_deref(), Some("Bosch SMV4HCX48E"));
    assert!(d.ocr_text.contains("BOSCH"), "{}", d.ocr_text);
}

#[test]
fn a_draft_whose_job_keeps_crashing_fails_and_a_lost_job_is_requeued() {
    if !tools_or_skip("a_draft_whose_job_keeps_crashing_fails_and_a_lost_job_is_requeued") {
        return;
    }
    let (dir, db, ingest) = setup();
    let plates = fixtures::nameplates().unwrap();
    let id = add_draft(dir.path(), &db, &plates[1].jpeg);
    {
        let conn = db.connect().unwrap();
        let job = jobs::claim(&conn, 1).unwrap().remove(0);
        conn.execute(
            "UPDATE jobs SET attempts = max_attempts WHERE id = ?1",
            [job.id],
        )
        .unwrap();
    }
    let r = ingest.recover().unwrap();
    assert_eq!(r.failed_nameplates, [id]);
    let conn = db.connect().unwrap();
    let d = nameplates::get(&conn, id).unwrap();
    assert_eq!(d.status, DraftStatus::Failed);
    assert!(d.error.unwrap().contains("interrupted"));

    // A pending draft without a job (e.g. restored from a backup) gets one.
    let other = add_draft(dir.path(), &db, &plates[2].jpeg);
    conn.execute("DELETE FROM jobs WHERE nameplate_id = ?1", [other])
        .unwrap();
    ingest.recover().unwrap();
    ingest.run_until_idle().unwrap();
    let d = nameplates::get(&conn, other).unwrap();
    assert_eq!(d.status, DraftStatus::Ready);
    assert_eq!(d.brand.as_deref(), Some("Samsung"));
}
