//! Page rendering into one buffer: PDFium draws straight into the
//! final format, rows padded to 4 bytes are packed, colours come out as
//! RGB and grey pages match the colour render. Skipped when PDFium is not
//! installed, unless MANUALHIVE_REQUIRE_PDFIUM=1 (CI).

use manualhive_ingest::fixtures::manual_pdf;
use manualhive_ingest::imagewrap;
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

#[test]
fn grey_and_colour_renders_agree_at_odd_widths() {
    if !pdfium_or_skip("grey_and_colour_renders_agree_at_odd_widths") {
        return;
    }
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(manual_pdf()).unwrap();
    // 595 pt at 101 dpi: 835 px wide, not a multiple of 4 (padded rows).
    let grey = doc.render_gray(0, 101.0).unwrap();
    assert_eq!(grey.width(), 835);
    assert_eq!(grey.height(), (842.0_f32 / 72.0 * 101.0).round() as u32);
    let rgb = doc.render(0, grey.width(), grey.height()).unwrap();
    assert_eq!((rgb.width(), rgb.height()), (grey.width(), grey.height()));
    let luma = image::DynamicImage::ImageRgb8(rgb.clone()).to_luma8();
    let diff: u64 = luma
        .as_raw()
        .iter()
        .zip(grey.as_raw())
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let mean = diff as f64 / f64::from(grey.width() * grey.height());
    assert!(mean < 2.0, "grey differs from the colour render by {mean}");
    // Text is there (dark pixels) and the paper is white, in every row
    // (a wrongly packed row would shift or smear).
    assert!(grey.as_raw().iter().any(|&p| p < 64));
    for y in [0, grey.height() / 2, grey.height() - 1] {
        assert_eq!(grey.get_pixel(0, y).0[0], 255, "row {y}");
        assert_eq!(grey.get_pixel(grey.width() - 1, y).0[0], 255, "row {y}");
    }
}

#[test]
fn colours_come_out_as_rgb() {
    if !pdfium_or_skip("colours_come_out_as_rgb") {
        return;
    }
    // A pure red picture wrapped into a PDF page.
    let mut img = image::RgbImage::new(41, 23);
    for p in img.pixels_mut() {
        *p = image::Rgb([230, 20, 10]);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let wrapped = imagewrap::image_to_pdf(&png.into_inner()).unwrap();
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(wrapped).unwrap();
    // 101 px wide: rows of 303 bytes padded to 304.
    let out = doc.render(0, 101, 1000).unwrap();
    assert_eq!(out.width(), 101);
    let mid = out.get_pixel(50, out.height() / 2).0;
    assert!(
        mid[0] > 200 && mid[1] < 60 && mid[2] < 60,
        "expected red, got {mid:?}"
    );
    let last = out.get_pixel(100, out.height() / 2).0;
    assert!(last[0] > 200 && last[2] < 60, "last column {last:?}");
}
