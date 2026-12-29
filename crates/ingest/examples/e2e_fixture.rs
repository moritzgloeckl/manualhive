//! Writes the PDFs used by the web end-to-end tests (`web/e2e`) into a
//! directory. Generated with the same PDF writer as the Rust fixtures, so no
//! binary file lives in the repository, and byte-for-byte reproducible for a
//! given PDFium build. Needs PDFium (to rasterise the scanned pages).
//!
//! - `dishwasher-manual.pdf`: a 4-page Bosch dishwasher manual with
//!   "descale" and the code E24 on page 2, an error-code table on page 3
//!   (E2, E15, E20, E24), and on page 4 a scanned (image-only) page reading
//!   "Error F05 drain blocked" that only OCR can read. Bookmarks give the
//!   viewer a table of contents.
//! - `washing-machine-manual.pdf`: a 3-page Miele washing machine manual
//!   whose error table (page 3) also has an E2.
//! - `coffee-machine-manual.pdf`: a 2-page De'Longhi coffee machine manual
//!   whose second page is a scan.
//! - `kettle-manual.pdf`: a 4-page kettle manual, English on pages 1–2 and
//!   German on pages 3–4 ("Descale" in English, only "Entkalken"/"Entkalkung"
//!   in German): household synonyms and "My language only".
//! - `codes/washer-display-codes.pdf`: a 2-page LG washing machine manual
//!   whose error table (page 2, code and meaning in cells of their own)
//!   holds display codes (`dE`, `UE`, `4C`), a two-part code (`F5 E1`) and
//!   a dotted one (`F.28`) (codes typed without their separator,
//!   display codes in the code index). In a folder of its own, so the plain
//!   `scripts/measure.sh` does not import it.
//! - `bosch-nameplate.jpg`, `miele-nameplate.jpg`, `siemens-nameplate.jpg`,
//!   … : photos of appliance nameplates (gallery import), see
//!   `fixtures::nameplates`.
//! - `bosch-cover.jpg`: a photo of a paper manual's cover (smart
//!   drawer purge), see `fixtures::manual_cover`.
//! - `slim/wm-3000-multilingual.pdf`: the 300-page multilingual manual of
//!   the slim edition, see `fixtures::slim_manual_pdf` (used by
//!   `MEASURE_SLIM=1 scripts/measure.sh`).
//! - With `--heavy` only: `slim/scan-near-cap.pdf` (10 pages, about
//!   30 MiB) and `slim/scan-over-cap.pdf` (30 pages, about 90 MiB),
//!   image-heavy "scanned" manuals (incompressible pictures, see
//!   `fixtures::write_heavy_manual`) for the slim edition's memory check:
//!   the first just fits under its source cap, the second does not.
//!   Also `slim/shared-a.pdf` and `slim/shared-b.pdf` (12 pages each, all
//!   naming one 15 MiB picture) and `slim/shared-all.pdf` (10 pages, 10
//!   pictures of about 3 MiB, every page naming all of them; about 31 MiB):
//!   pages that share their resources, see
//!   `fixtures::write_shared_image_manual`. Written page by page, never
//!   held in memory.
//!
//! Usage: `cargo run -p manualhive-ingest --example e2e_fixture -- <out-dir> [--heavy]`

use std::path::Path;
use std::process::ExitCode;

use manualhive_ingest::IngestError;
use manualhive_ingest::fixtures::{
    manual_cover, nameplates, ocr_document, scan_page, slim_manual_pdf, write_heavy_manual,
    write_shared_image_manual,
};
use manualhive_ingest::pdfwrite::{Bookmark, Document, Page};

fn bookmark(title: &str, page: usize) -> Bookmark {
    Bookmark {
        level: 0,
        title: title.into(),
        page,
    }
}

/// A page of body lines under a heading, 18 pt apart.
fn page(heading: &str, lines: &[&str]) -> Page {
    let mut p = Page::a4().heading(72.0, 760.0, 22.0, heading);
    for (i, line) in lines.iter().enumerate() {
        p = p.text(72.0, 730.0 - 18.0 * i as f32, 12.0, line);
    }
    p
}

fn dishwasher() -> Result<Document, IngestError> {
    let p1 = Page::a4()
        .heading(72.0, 760.0, 22.0, "Bosch Dishwasher SMV4HCX48E")
        .heading(72.0, 720.0, 16.0, "Instructions for use")
        .text(
            72.0,
            690.0,
            12.0,
            "Read these instructions before using the appliance.",
        )
        .text(
            72.0,
            672.0,
            12.0,
            "Load the baskets and close the door firmly.",
        );
    let p2 = page(
        "Care and maintenance",
        &[
            "Descale the appliance every three months.",
            "Fill the salt container and run the programme Intensive.",
            "Clean the filters under running water.",
            "If the display shows E24, the filters are blocked.",
        ],
    );
    let p3 = page(
        "Error codes",
        &[
            "E24 Drain blocked. Clean the filters and the drain pump.",
            "E15 Water protection system has triggered.",
            "E2 Water supply interrupted. Open the tap fully.",
            "E20 Heater fault. Call customer service.",
        ],
    );
    // A scanned page: 200 dpi is enough for tesseract and keeps the file small.
    let p4 = scan_page(&ocr_document().to_bytes(), 0, 200.0)?;
    Ok(Document {
        pages: vec![p1, p2, p3, p4],
        bookmarks: vec![
            bookmark("Instructions for use", 0),
            bookmark("Care and maintenance", 1),
            bookmark("Error codes", 2),
            bookmark("Service note (scanned)", 3),
        ],
        info: vec![("Title".into(), "Dishwasher manual".into())],
    })
}

fn washing_machine() -> Document {
    Document {
        pages: vec![
            page(
                "Miele Washing machine WWD320",
                &[
                    "Operating instructions",
                    "Read these instructions before installing the machine.",
                ],
            ),
            page(
                "Programmes",
                &[
                    "Cottons 60 for normally soiled laundry.",
                    "Woollens for hand-washable wool.",
                ],
            ),
            page(
                "Fault messages",
                &[
                    "E2 Door is not locked. Close the door until it clicks.",
                    "F53 Detergent dispensing fault.",
                ],
            ),
        ],
        bookmarks: vec![bookmark("Fault messages", 2)],
        info: vec![("Title".into(), "Washing machine manual".into())],
    }
}

fn coffee_machine() -> Result<Document, IngestError> {
    let scanned = Document {
        pages: vec![
            Page::a4()
                .heading(72.0, 700.0, 28.0, "Cleaning the brewing unit")
                .text(
                    72.0,
                    640.0,
                    16.0,
                    "Rinse the brewing unit under running water every week.",
                ),
        ],
        ..Default::default()
    };
    Ok(Document {
        pages: vec![
            page(
                "De'Longhi Coffee machine ECAM22110",
                &[
                    "Instructions for use",
                    "Fill the water tank before switching the machine on.",
                ],
            ),
            scan_page(&scanned.to_bytes(), 0, 200.0)?,
        ],
        info: vec![("Title".into(), "Coffee machine manual".into())],
        ..Default::default()
    })
}

fn kettle() -> Document {
    Document {
        pages: vec![
            page(
                "Electric kettle WK200",
                &[
                    "Read these instructions carefully before using the kettle.",
                    "Fill the kettle with fresh water up to the maximum mark.",
                    "Never switch the kettle on when it is empty.",
                ],
            ),
            page(
                "Descaling",
                &[
                    "Descale the kettle every month when your water is hard.",
                    "Fill it with water and vinegar, boil once and rinse well.",
                    "Limescale makes the kettle slower and louder.",
                ],
            ),
            page(
                "Wasserkocher WK200",
                &[
                    "Lesen Sie diese Anleitung sorgfältig, bevor Sie das Gerät benutzen.",
                    "Füllen Sie den Wasserkocher mit frischem Wasser bis zur Markierung.",
                    "Schalten Sie den Wasserkocher niemals leer ein.",
                ],
            ),
            page(
                "Entkalkung",
                &[
                    "Entkalken Sie den Wasserkocher jeden Monat, wenn Ihr Wasser hart ist.",
                    "Füllen Sie ihn mit Wasser und Essig, kochen Sie einmal auf und spülen Sie gut.",
                    "Kalk macht den Wasserkocher langsamer und lauter.",
                ],
            ),
        ],
        bookmarks: vec![bookmark("English", 0), bookmark("Deutsch", 2)],
        info: vec![("Title".into(), "Kettle manual".into())],
    }
}

fn washer_display_codes() -> Document {
    let mut table = Page::a4().heading(72.0, 760.0, 22.0, "Error messages");
    for (i, (code, meaning)) in [
        (
            "dE",
            "The door is not closed. Close the door until it clicks.",
        ),
        (
            "UE",
            "The load is out of balance. Redistribute the laundry.",
        ),
        ("4C", "Water supply problem. Make sure the tap is open."),
        ("F5 E1", "The door lock is faulty. Call the service centre."),
        ("F.28", "The heater did not start. Call the service centre."),
    ]
    .iter()
    .enumerate()
    {
        let y = 720.0 - 22.0 * i as f32;
        table = table
            .text(72.0, y, 12.0, code)
            .text(140.0, y, 12.0, meaning);
    }
    Document {
        pages: vec![
            page(
                "LG Washing machine F4WV709P1E",
                &[
                    "Owner's manual",
                    "Le mode de lavage dépend de la charge et de la saleté du linge.",
                ],
            ),
            table,
        ],
        bookmarks: vec![bookmark("Error messages", 1)],
        info: vec![("Title".into(), "LG washer manual".into())],
    }
}

fn write_all(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let pdfium = |e: IngestError| format!("cannot build the fixtures (is PDFium installed?): {e}");
    for (name, doc) in [
        ("dishwasher-manual.pdf", dishwasher().map_err(pdfium)?),
        ("washing-machine-manual.pdf", washing_machine()),
        (
            "coffee-machine-manual.pdf",
            coffee_machine().map_err(pdfium)?,
        ),
        ("kettle-manual.pdf", kettle()),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, doc.to_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    for plate in nameplates().map_err(pdfium)? {
        let path = dir.join(plate.name);
        std::fs::write(&path, &plate.jpeg)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    let codes = dir.join("codes");
    std::fs::create_dir_all(&codes)
        .map_err(|e| format!("cannot create {}: {e}", codes.display()))?;
    let path = codes.join("washer-display-codes.pdf");
    std::fs::write(&path, washer_display_codes().to_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let path = dir.join("bosch-cover.jpg");
    std::fs::write(&path, manual_cover().map_err(pdfium)?)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    // Not imported by the e2e tests or the plain measure (another folder):
    // `MEASURE_SLIM=1 scripts/measure.sh` slims it.
    let slim = dir.join("slim");
    std::fs::create_dir_all(&slim).map_err(|e| format!("cannot create {}: {e}", slim.display()))?;
    let path = slim.join("wm-3000-multilingual.pdf");
    std::fs::write(&path, slim_manual_pdf())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

/// The image-heavy scans of `--heavy` (see the module docs).
fn write_heavy(dir: &Path) -> Result<(), String> {
    let slim = dir.join("slim");
    std::fs::create_dir_all(&slim).map_err(|e| format!("cannot create {}: {e}", slim.display()))?;
    for (name, pages, seed) in [("scan-near-cap.pdf", 10, 1), ("scan-over-cap.pdf", 30, 2)] {
        let path = slim.join(name);
        let file = std::fs::File::create(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut out = write_heavy_manual(std::io::BufWriter::new(file), pages, 1024, seed)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        std::io::Write::flush(&mut out)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    for (name, label, pages, images, side, seed) in [
        ("shared-a.pdf", "Dryer", 12, 1, 2280, 3),
        ("shared-b.pdf", "Condenser", 12, 1, 2280, 4),
        ("shared-all.pdf", "Dishwasher", 10, 10, 1050, 5),
    ] {
        let path = slim.join(name);
        let file = std::fs::File::create(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut out = write_shared_image_manual(
            std::io::BufWriter::new(file),
            label,
            pages,
            images,
            side,
            seed,
        )
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        std::io::Write::flush(&mut out)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(out) = args.next() else {
        eprintln!("usage: e2e_fixture <out-dir> [--heavy]");
        return ExitCode::FAILURE;
    };
    let heavy = args.next().is_some_and(|a| a == "--heavy");
    let written = write_all(Path::new(&out)).and_then(|()| {
        if heavy {
            write_heavy(Path::new(&out))
        } else {
            Ok(())
        }
    });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("e2e_fixture: {e}");
            ExitCode::FAILURE
        }
    }
}
