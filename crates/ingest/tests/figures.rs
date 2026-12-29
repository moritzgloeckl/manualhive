//! Figure detection on generated PDFs with embedded images, through
//! PDFium: boxes of image objects within a tolerance, icon rows with their
//! meaning, no figures on a page of text alone, scanned pages and photos.
//! Skips (with a message) when PDFium is missing, unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 (set in CI).

use manualhive_db::ai_figures::{FigureBox, FigureKind};
use manualhive_ingest::figures::{self, PageInfo};
use manualhive_ingest::{fixtures, pdf};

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

/// A box in points from the bottom-left (A4) as a normalized box from the
/// top-left.
fn norm(x: f32, y: f32, w: f32, h: f32) -> FigureBox {
    let (pw, ph) = (595.0f64, 842.0f64);
    FigureBox {
        x0: f64::from(x) / pw,
        y0: (ph - f64::from(y + h)) / ph,
        x1: f64::from(x + w) / pw,
        y1: (ph - f64::from(y)) / ph,
    }
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn image_objects_are_found_with_their_boxes() {
    if !pdfium_or_skip("image_objects_are_found_with_their_boxes") {
        return;
    }
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(fixtures::figures_pdf()).unwrap();

    // The raw image boxes match where the images were placed.
    let icons = doc.image_boxes(1).unwrap();
    assert_eq!(icons.len(), fixtures::FIGURE_ICONS.len());
    for (b, &(_, x, y, w, h)) in icons.iter().zip(fixtures::FIGURE_ICONS) {
        let want = norm(x, y, w, h);
        for (got, exp) in [
            (b.x0, want.x0),
            (b.y0, want.y0),
            (b.x1, want.x1),
            (b.y1, want.y1),
        ] {
            assert!(close(got, exp, 0.002), "{b:?} vs {want:?}");
        }
    }

    // Page 1 is text only: no image, no figure.
    let p1 = doc.extract_page(0).unwrap();
    assert!(doc.image_boxes(0).unwrap().is_empty());
    let found = figures::detect(
        &doc,
        0,
        PageInfo {
            photo: false,
            ocr: false,
            words: &p1.words,
        },
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");

    // Page 2: each icon row is one figure holding the icon and its meaning.
    let p2 = doc.extract_page(1).unwrap();
    let found = figures::detect(
        &doc,
        1,
        PageInfo {
            photo: false,
            ocr: false,
            words: &p2.words,
        },
    )
    .unwrap();
    assert_eq!(found.len(), 3, "{found:?}");
    for (f, &(_, x, y, w, h)) in found.iter().zip(fixtures::FIGURE_ICONS) {
        assert_eq!(f.kind, FigureKind::Image);
        let icon = norm(x, y, w, h);
        let b = f.bbox;
        assert!(close(b.x0, icon.x0, 0.01), "{b:?}");
        assert!(
            close(b.y0, icon.y0, 0.01) && close(b.y1, icon.y1, 0.01),
            "{b:?}"
        );
        // It reaches over the words to the right of the icon.
        assert!(b.x1 > icon.x1 + 0.1, "{b:?}");
        assert!(b.x1 < 0.5, "{b:?}");
    }

    // Page 3: the exploded view, within a tolerance.
    let (_, x, y, w, h) = fixtures::FIGURE_DIAGRAM;
    let p3 = doc.extract_page(2).unwrap();
    let found = figures::detect(
        &doc,
        2,
        PageInfo {
            photo: false,
            ocr: false,
            words: &p3.words,
        },
    )
    .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let want = norm(x, y, w, h);
    let b = found[0].bbox;
    for (got, exp) in [
        (b.x0, want.x0),
        (b.y0, want.y0),
        (b.x1, want.x1),
        (b.y1, want.y1),
    ] {
        assert!(close(got, exp, 0.01), "{b:?} vs {want:?}");
    }

    // The crop shows the diagram, scaled to the asked size.
    let crop = doc.render_crop(2, b, 600).unwrap();
    let long = crop.width().max(crop.height());
    assert!(
        (580..=620).contains(&long),
        "{}x{}",
        crop.width(),
        crop.height()
    );
    let ratio = f64::from(crop.width()) / f64::from(crop.height());
    assert!(close(ratio, f64::from(w) / f64::from(h), 0.05), "{ratio}");
}

#[test]
fn a_scanned_page_has_regions_and_a_photo_is_one_figure() {
    if !pdfium_or_skip("a_scanned_page_has_regions_and_a_photo_is_one_figure") {
        return;
    }
    let engine = pdf::engine().unwrap();
    // Page 3 of the figures manual, "scanned": its words come from the
    // born-digital page here (OCR would find the same ones).
    let words = {
        let doc = engine.open_bytes(fixtures::figures_pdf()).unwrap();
        doc.extract_page(2).unwrap().words
    };
    let scanned = fixtures::scan(&fixtures::figures_pdf(), 2, 100.0).unwrap();
    let doc = engine.open_bytes(scanned).unwrap();
    let found = figures::detect(
        &doc,
        0,
        PageInfo {
            photo: false,
            ocr: true,
            words: &words,
        },
    )
    .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, FigureKind::Region);
    let (_, x, y, w, h) = fixtures::FIGURE_DIAGRAM;
    let want = norm(x, y, w, h);
    let b = found[0].bbox;
    for (got, exp) in [
        (b.x0, want.x0),
        (b.y0, want.y0),
        (b.x1, want.x1),
        (b.y1, want.y1),
    ] {
        assert!(close(got, exp, 0.03), "{b:?} vs {want:?}");
    }

    drop(doc);
    let photo =
        manualhive_ingest::imagewrap::image_to_pdf(&fixtures::fuse_box_photo(true).unwrap())
            .unwrap();
    let doc = engine.open_bytes(photo).unwrap();
    let found = figures::detect(
        &doc,
        0,
        PageInfo {
            photo: true,
            ocr: true,
            words: &[],
        },
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, FigureKind::Photo);
    assert_eq!(
        found[0].bbox,
        FigureBox {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 1.0
        }
    );
}

/// A crop draws only its own part of the page: the bitmap stays
/// small for a tiny icon on A4 and bounded for a whole page, and the
/// pixels are those of the full page render.
#[test]
fn a_crop_renders_only_its_part_of_the_page() {
    if !pdfium_or_skip("a_crop_renders_only_its_part_of_the_page") {
        return;
    }
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(fixtures::figures_pdf()).unwrap();

    // A 24 pt icon asked at 1600 px: zoom capped, a small bitmap.
    let (_, x, y, w, h) = fixtures::FIGURE_ICONS[0];
    let icon = norm(x, y, w, h);
    let crop = doc.render_crop(1, icon, 1600).unwrap();
    let px = pdf::last_crop_bitmap_pixels();
    assert_eq!(px, u64::from(crop.width() * crop.height()));
    // At most the zoom cap (6000 px for the page's 842 pt): ~171 px.
    assert!(crop.width() <= 200 && crop.height() <= 200, "{crop:?}");
    assert!(px < 50_000, "{px}");
    // The icon is drawn (dark arms on white).
    assert!(crop.pixels().any(|p| p.0[0] < 100), "the icon is missing");

    // The whole page asked at 4096 px: bounded by MAX_CROP_PIXELS.
    let page = FigureBox {
        x0: 0.0,
        y0: 0.0,
        x1: 1.0,
        y1: 1.0,
    };
    doc.render_crop(1, page, 4096).unwrap();
    assert!(pdf::last_crop_bitmap_pixels() <= pdf::MAX_CROP_PIXELS as u64 * 101 / 100);

    // At the page's own scale, the crop is the full render's part.
    let full = doc.render(2, 595, 842).unwrap();
    let (_, x, y, w, h) = fixtures::FIGURE_DIAGRAM;
    let b = norm(x, y, w, h);
    let crop = doc.render_crop(2, b, w.max(h).round() as u32).unwrap();
    let (cx, cy) = ((b.x0 * 595.0).floor() as u32, (b.y0 * 842.0).floor() as u32);
    assert!(
        crop.width().abs_diff(w as u32) <= 2 && crop.height().abs_diff(h as u32) <= 2,
        "{crop:?}"
    );
    let mut diff = 0u64;
    let mut n = 0u64;
    for (px, py, p) in crop.enumerate_pixels() {
        if cx + px >= full.width() || cy + py >= full.height() {
            continue;
        }
        let q = full.get_pixel(cx + px, cy + py);
        diff +=
            p.0.iter()
                .zip(q.0)
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
        n += 3;
    }
    assert!(diff / n.max(1) <= 4, "mean difference {}", diff / n.max(1));
}

/// Image boxes on a rotated page and on a page with a crop box
/// are in display coordinates (rotation applied, the crop box's origin).
#[test]
fn image_boxes_follow_rotation_and_the_crop_box() {
    if !pdfium_or_skip("image_boxes_follow_rotation_and_the_crop_box") {
        return;
    }
    use manualhive_ingest::pdfwrite::{Document, Item, Page};
    let image = || fixtures::diagram_image(40, 20);
    let (x, y, w, h) = (150.0f32, 300.0f32, 100.0f32, 50.0f32);

    // `/Rotate 90`: displayed 842 × 595; the page's bottom-left corner is
    // the top-left one as displayed, its left edge the top.
    let mut rotated = Page::a4();
    rotated.rotate = 90;
    rotated.items.push(Item::Image {
        x,
        y,
        w,
        h,
        image: image(),
    });
    // A crop box [100 200 500 700]: displayed 400 × 500.
    let mut cropped = Page::a4();
    cropped.crop = Some([100.0, 200.0, 500.0, 700.0]);
    cropped.items.push(Item::Image {
        x,
        y,
        w,
        h,
        image: image(),
    });
    let bytes = Document {
        pages: vec![rotated, cropped],
        ..Default::default()
    }
    .to_bytes();
    let engine = pdf::engine().unwrap();
    let doc = engine.open_bytes(bytes).unwrap();

    let (pw, ph) = (595.0f64, 842.0f64);
    let (x, y, w, h) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
    let want_rotated = FigureBox {
        x0: y / ph,
        y0: x / pw,
        x1: (y + h) / ph,
        y1: (x + w) / pw,
    };
    let want_cropped = FigureBox {
        x0: (x - 100.0) / 400.0,
        y0: (700.0 - (y + h)) / 500.0,
        x1: (x + w - 100.0) / 400.0,
        y1: (700.0 - y) / 500.0,
    };
    for (index, want) in [(0, want_rotated), (1, want_cropped)] {
        let boxes = doc.image_boxes(index).unwrap();
        assert_eq!(boxes.len(), 1, "page {index}: {boxes:?}");
        let b = boxes[0];
        for (got, exp) in [
            (b.x0, want.x0),
            (b.y0, want.y0),
            (b.x1, want.x1),
            (b.y1, want.y1),
        ] {
            assert!(close(got, exp, 0.003), "page {index}: {b:?} vs {want:?}");
        }
        // The crop of that box shows the picture (its dark frame), as
        // displayed.
        let crop = doc.render_crop(index, b, 200).unwrap();
        let ratio = f64::from(crop.width()) / f64::from(crop.height());
        let want_ratio = (want.x1 - want.x0) * if index == 0 { 842.0 } else { 400.0 }
            / ((want.y1 - want.y0) * if index == 0 { 595.0 } else { 500.0 });
        assert!(
            close(ratio, want_ratio, 0.1),
            "page {index}: {ratio} vs {want_ratio}"
        );
        assert!(
            crop.pixels().any(|p| p.0[0] < 100),
            "page {index}: blank crop"
        );
    }
    assert_eq!(doc.page_size(0).unwrap(), (842.0, 595.0));
    assert_eq!(doc.page_size(1).unwrap(), (400.0, 500.0));
}
