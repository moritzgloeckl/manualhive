//! Label sheets rendered with PDFium and scanned with a pure-Rust QR
//! decoder (rqrr): every sticker's code must decode to its URL and its code
//! must be in the text layer. Skipped when PDFium is not installed, unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 (CI).
//!
//! Set MANUALHIVE_LABEL_PNG=<path> to also write the rendered first page.

use manualhive_ingest::labelsheet::{Layout, Sticker, render};
use manualhive_ingest::pdf;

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

/// Decodes every QR code in a grayscale render; sorted.
fn decode_all(img: &image::GrayImage) -> Vec<String> {
    let mut prepared = rqrr::PreparedImage::prepare(img.clone());
    let mut out: Vec<String> = prepared
        .detect_grids()
        .into_iter()
        .filter_map(|g| g.decode().ok().map(|(_, content)| content))
        .collect();
    out.sort();
    out
}

fn stickers(codes: &[&str]) -> Vec<Sticker> {
    codes
        .iter()
        .map(|c| Sticker {
            code: (*c).into(),
            url: format!("https://manuals.example.net/go/{c}"),
            caption: format!("Dishwasher (Bosch SMV4HCX48E) · Error codes {c}"),
        })
        .collect()
}

#[test]
fn a4_sheet_decodes_at_every_position() {
    if !pdfium_or_skip("a4_sheet_decodes_at_every_position") {
        return;
    }
    // Start at position 18 of 21: five stickers, the last on a second sheet.
    let codes = ["7K2Q", "AB12", "XYZ9", "M3N4P", "0Z0Z0Z"];
    let bytes = render(&stickers(&codes), Layout::AveryL7160, 18).unwrap();
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(bytes).unwrap();
    assert_eq!(doc.page_count(), 2);
    let (w, h) = doc.page_size(0).unwrap();
    assert!(
        (w - 595.3).abs() < 0.5 && (h - 841.9).abs() < 0.5,
        "{w}x{h}"
    );

    let first = doc.render_gray(0, 200.0).unwrap();
    if let Ok(path) = std::env::var("MANUALHIVE_LABEL_PNG") {
        first.save(path).unwrap();
    }
    let mut decoded = decode_all(&first);
    decoded.extend(decode_all(&doc.render_gray(1, 200.0).unwrap()));
    decoded.sort();
    let mut want: Vec<String> = codes
        .iter()
        .map(|c| format!("https://manuals.example.net/go/{c}"))
        .collect();
    want.sort();
    assert_eq!(decoded, want);

    // The codes are real text (searchable, selectable) on the right sheet.
    let text0 = doc.extract_page(0).unwrap().text;
    let text1 = doc.extract_page(1).unwrap().text;
    for c in &codes[..4] {
        assert!(text0.contains(c), "{c} not on sheet 1: {text0}");
    }
    assert!(text1.contains("0Z0Z0Z"), "{text1}");
    assert!(text0.contains("Dishwasher"));
    assert!(text0.contains("manuals.example.net/go/7K2Q"));
}

#[test]
fn brother_label_decodes() {
    if !pdfium_or_skip("brother_label_decodes") {
        return;
    }
    let bytes = render(&stickers(&["7K2Q"]), Layout::BrotherQl62, 1).unwrap();
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(bytes).unwrap();
    assert_eq!(doc.page_count(), 1);
    let (w, h) = doc.page_size(0).unwrap();
    assert!((w - 175.7).abs() < 0.5 && (h - 82.2).abs() < 0.5, "{w}x{h}");
    // A 300 dpi thermal printer.
    let img = doc.render_gray(0, 300.0).unwrap();
    assert_eq!(decode_all(&img), ["https://manuals.example.net/go/7K2Q"]);
    assert!(doc.extract_page(0).unwrap().text.contains("7K2Q"));
}
