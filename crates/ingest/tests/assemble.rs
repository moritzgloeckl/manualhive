//! Page import for the slim edition: pages of several real PDFs
//! copied into a new one with PDFium, in the requested order, with their
//! text layer intact (nothing rasterised). Skipped when PDFium is not
//! installed, unless MANUALHIVE_REQUIRE_PDFIUM=1 (CI).

use manualhive_ingest::fixtures::numbered_pdf;
use manualhive_ingest::pdf::{self, AssemblyPart};

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED {test}: PDFium not found");
    false
}

#[test]
fn pages_are_imported_in_order_with_their_text() {
    if !pdfium_or_skip("pages_are_imported_in_order_with_their_text") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pdf");
    let b = dir.path().join("b.pdf");
    std::fs::write(&a, numbered_pdf(10)).unwrap();
    std::fs::write(&b, numbered_pdf(4)).unwrap();
    let out = dir.path().join("out.pdf");
    let mut steps = 0;
    let engine = pdf::engine().unwrap();
    let n = engine
        .assemble(
            &[
                AssemblyPart {
                    path: b.clone(),
                    name: "Quick guide".into(),
                    pages: vec![3],
                },
                AssemblyPart {
                    path: a.clone(),
                    name: "Manual".into(),
                    pages: vec![0, 1, 2, 8, 5],
                },
                AssemblyPart {
                    path: b.clone(),
                    name: "Quick guide".into(),
                    pages: vec![],
                },
            ],
            &out,
            || steps += 1,
        )
        .unwrap();
    assert_eq!((n, steps), (6, 3));
    let doc = engine.open(&out).unwrap();
    let texts: Vec<String> = (0..doc.page_count())
        .map(|i| doc.extract_page(i).unwrap().text.trim().to_owned())
        .collect();
    assert_eq!(
        texts,
        [
            "Page 4 of 4",
            "Page 1 of 10",
            "Page 2 of 10",
            "Page 3 of 10",
            "Page 9 of 10",
            "Page 6 of 10"
        ]
    );
    drop(doc);
    // A page outside its source fails the whole assembly; the error names
    // the document, never its path.
    let err = engine
        .assemble(
            &[AssemblyPart {
                path: b.clone(),
                name: "Quick guide".into(),
                pages: vec![4],
            }],
            &dir.path().join("bad.pdf"),
            || {},
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("page 5 is not in Quick guide"), "{err}");
    // So does a damaged or missing source.
    let broken = dir.path().join("broken.pdf");
    let bytes = std::fs::read(&b).unwrap();
    std::fs::write(&broken, &bytes[..bytes.len() / 3]).unwrap();
    for path in [broken, dir.path().join("missing.pdf")] {
        let err = engine
            .assemble(
                &[AssemblyPart {
                    path,
                    name: "Old manual".into(),
                    pages: vec![0],
                }],
                &dir.path().join("bad.pdf"),
                || {},
            )
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("Old manual: "), "{err}");
        let dir_name = dir.path().to_string_lossy().into_owned();
        assert!(!err.contains(&dir_name) && !err.contains(".pdf"), "{err}");
    }
}

/// Importing some pages of an image-heavy source copies only those pages'
/// pictures (the output grows with what is imported, not with the source:
/// the slim edition's memory cap relies on it).
#[test]
fn only_the_selected_pages_pictures_are_copied() {
    use manualhive_ingest::fixtures::heavy_manual_pdf;
    if !pdfium_or_skip("only_the_selected_pages_pictures_are_copied") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("scan.pdf");
    // 6 pages, each with a 256×256 noise picture (192 KiB, incompressible).
    let bytes = heavy_manual_pdf(6, 256, 42);
    assert!(bytes.len() > 6 * 196_608, "{}", bytes.len());
    std::fs::write(&src, &bytes).unwrap();
    let engine = pdf::engine().unwrap();
    let doc = engine.open(&src).unwrap();
    assert_eq!(doc.page_count(), 6);
    let text = doc.extract_page(2).unwrap().text;
    assert!(text.contains("Scanned page 3"), "{text}");
    assert_eq!(
        manualhive_ingest::lang::detect_any(&text).as_deref(),
        Some("en")
    );
    drop(doc);
    let out = dir.path().join("out.pdf");
    let n = engine
        .assemble(
            &[AssemblyPart {
                path: src,
                name: "Scan".into(),
                pages: vec![4],
            }],
            &out,
            || {},
        )
        .unwrap();
    assert_eq!(n, 1);
    let size = std::fs::metadata(&out).unwrap().len();
    assert!(
        (196_608..2 * 196_608).contains(&size),
        "one page's picture, not the source's: {size} of {} bytes",
        bytes.len()
    );
}

/// The generated 300-page fixture reads back as laid out: running text and
/// safety pages are told apart by open language detection, figure pages
/// have too little text to tell.
#[test]
fn the_slim_fixture_reads_back_as_laid_out() {
    use manualhive_ingest::fixtures::{SLIM_PAGES, SlimPage, slim_layout, slim_manual_pdf};
    use manualhive_ingest::lang::detect_any;
    if !pdfium_or_skip("the_slim_fixture_reads_back_as_laid_out") {
        return;
    }
    let bytes = slim_manual_pdf();
    assert!(bytes.len() < 1_000_000, "{} bytes", bytes.len());
    let doc = pdf::engine().unwrap().open_bytes(bytes).unwrap();
    assert_eq!(doc.page_count(), SLIM_PAGES);
    for (i, kind) in slim_layout().into_iter().enumerate() {
        let text = doc.extract_page(i).unwrap().text;
        let got = detect_any(&text);
        match kind {
            SlimPage::Text(l) | SlimPage::Safety(l) => {
                assert_eq!(got.as_deref(), Some(l), "page {}: {text}", i + 1)
            }
            SlimPage::Diagram => assert_eq!(got, None, "page {}", i + 1),
        }
    }
}

/// Pages that share their pictures (every page's resources name the same
/// image), split into several parts by pins interleaved across two
/// documents: each source is imported once, so the output holds one copy
/// of each document's picture, not one per part, and the pages still come
/// out in the order asked for.
#[test]
fn shared_pictures_are_copied_once_however_pins_split_a_document() {
    use manualhive_ingest::fixtures::shared_image_pdf;
    if !pdfium_or_skip("shared_pictures_are_copied_once_however_pins_split_a_document") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pdf");
    let b = dir.path().join("b.pdf");
    // 8 pages each, one 256×256 noise picture (192 KiB) named by all.
    const PICTURE: u64 = 256 * 256 * 3;
    std::fs::write(&a, shared_image_pdf("Manual A", 8, 1, 256, 1)).unwrap();
    std::fs::write(&b, shared_image_pdf("Manual B", 8, 1, 256, 2)).unwrap();
    let part = |path: &std::path::PathBuf, name: &str, pages: Vec<usize>| AssemblyPart {
        path: path.clone(),
        name: name.into(),
        pages,
    };
    // Six alternating pins, then each document's other pages.
    let mut parts = Vec::new();
    for (i, page) in [0, 0, 2, 3, 4, 1].into_iter().enumerate() {
        if i % 2 == 0 {
            parts.push(part(&a, "Manual A", vec![page]));
        } else {
            parts.push(part(&b, "Manual B", vec![page]));
        }
    }
    parts.push(part(&a, "Manual A", vec![1, 3, 5, 6, 7]));
    parts.push(part(&b, "Manual B", vec![2, 4, 5, 6, 7]));
    assert_eq!(pdf::assembly_steps(&parts), 3);
    let out = dir.path().join("out.pdf");
    let engine = pdf::engine().unwrap();
    let mut steps = 0;
    let n = engine.assemble(&parts, &out, || steps += 1).unwrap();
    assert_eq!((n, steps), (16, 3));
    let size = std::fs::metadata(&out).unwrap().len();
    assert!(
        (2 * PICTURE..3 * PICTURE).contains(&size),
        "one copy of each document's picture, not one per part: {size} bytes"
    );
    let doc = engine.open(&out).unwrap();
    let heads: Vec<String> = (0..doc.page_count())
        .map(|i| {
            let text = doc.extract_page(i).unwrap().text;
            text.lines().next().unwrap_or_default().trim().to_owned()
        })
        .collect();
    drop(doc);
    let expected: Vec<String> = [
        ("A", 1),
        ("B", 1),
        ("A", 3),
        ("B", 4),
        ("A", 5),
        ("B", 2),
        ("A", 2),
        ("A", 4),
        ("A", 6),
        ("A", 7),
        ("A", 8),
        ("B", 3),
        ("B", 5),
        ("B", 6),
        ("B", 7),
        ("B", 8),
    ]
    .iter()
    .map(|(doc, n)| format!("Manual {doc} page {n}"))
    .collect();
    assert_eq!(heads, expected);
    let mut files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["a.pdf", "b.pdf", "out.pdf"], "no staging file left");
}

/// When the final copy fails after the staging document was
/// written (pinned pages first need it), the staging file is removed and
/// nothing is left behind. A page asked for twice appears twice.
#[test]
fn the_staging_file_is_removed_when_the_final_copy_fails() {
    if !pdfium_or_skip("the_staging_file_is_removed_when_the_final_copy_fails") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pdf");
    std::fs::write(&a, numbered_pdf(5)).unwrap();
    let parts = [AssemblyPart {
        path: a.clone(),
        name: "Manual".into(),
        // Out of order: the reorder goes through the staging file.
        pages: vec![3, 0, 3],
    }];
    let engine = pdf::engine().unwrap();
    // The output path is a directory, so the final save fails.
    let out = dir.path().join("slim.pdf");
    std::fs::create_dir(&out).unwrap();
    assert!(engine.assemble(&parts, &out, || {}).is_err());
    let left: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let mut left = left;
    left.sort();
    assert_eq!(left, ["a.pdf", "slim.pdf"], "staging file left behind");
    // The same parts into a real file: the repeated page is there twice.
    let ok = dir.path().join("ok.pdf");
    assert_eq!(engine.assemble(&parts, &ok, || {}).unwrap(), 3);
    let doc = engine.open(&ok).unwrap();
    let texts: Vec<String> = (0..doc.page_count())
        .map(|i| doc.extract_page(i).unwrap().text.trim().to_owned())
        .collect();
    assert_eq!(texts, ["Page 4 of 5", "Page 1 of 5", "Page 4 of 5"]);
    drop(doc);
    assert!(!dir.path().join("ok.stage.pdf").exists());
}
