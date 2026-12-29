//! Figure detection and image preparation for AI ingest.
//! Nothing here talks to a model: it finds where
//! the figures of a page are and makes the pictures a vision model may see.
//!
//! - **Born-digital pages** ([`figure_boxes`]): the boxes of the PDF's image
//!   objects ([`crate::pdf::Doc::image_boxes`]). Specks and rules are
//!   dropped, as is a full-page background behind a page of text. A small
//!   image (an icon or symbol) takes in the words to its right on the same
//!   line, so a legend row ("❄ Super freeze") is one figure with its
//!   meaning; touching boxes are merged. A page of text alone has none.
//! - **Scanned pages** ([`scan_boxes`]): the page is rendered small and cut
//!   into a grid; cells with ink but no OCR'd word are joined into regions,
//!   and regions large enough are figures.
//! - **Photos and scanned notes** (documents uploaded as pictures): the
//!   whole picture is one figure.
//! - **Images sent out** ([`vision_jpeg`]): re-encoded from raw pixels as a
//!   baseline JPEG, scaled to fit the configured size. Re-encoding drops
//!   everything but the pixels: EXIF (camera, GPS position), XMP, IPTC,
//!   comments and ICC profiles never leave the server.

use std::io::Cursor;

use image::{DynamicImage, GrayImage, ImageFormat, RgbImage};
use manualhive_db::ai_figures::{FigureBox, FigureKind, NewFigure};
use manualhive_db::pages::WordBox;

use crate::IngestError;

/// Most figures kept per page.
pub const MAX_FIGURES_PER_PAGE: usize = 12;
/// Smallest image kept (fraction of the page side): smaller are bullets,
/// rules and specks.
const MIN_SIDE: f64 = 0.02;
/// An image this small on both sides is an icon or symbol.
const ICON_SIDE: f64 = 0.12;
/// How far right of an icon its words may start (fraction of the width).
const ICON_REACH: f64 = 0.4;
/// An image covering this much of a page with this many words is a
/// background.
const BACKGROUND_AREA: f64 = 0.85;
const BACKGROUND_WORDS: usize = 40;
/// Boxes closer than this are merged.
const MERGE_GAP: f64 = 0.008;
/// Padding around a figure.
const PAD: f64 = 0.004;

fn union(a: FigureBox, b: FigureBox) -> FigureBox {
    FigureBox {
        x0: a.x0.min(b.x0),
        y0: a.y0.min(b.y0),
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
    }
}

fn near(a: &FigureBox, b: &FigureBox, gap: f64) -> bool {
    a.x0 <= b.x1 + gap && b.x0 <= a.x1 + gap && a.y0 <= b.y1 + gap && b.y0 <= a.y1 + gap
}

/// Merges boxes that touch (within `gap`) until none do.
fn merge(mut boxes: Vec<FigureBox>, gap: f64) -> Vec<FigureBox> {
    loop {
        let mut merged = false;
        let mut out: Vec<FigureBox> = Vec::with_capacity(boxes.len());
        for b in boxes {
            if let Some(o) = out.iter_mut().find(|o| near(o, &b, gap)) {
                *o = union(*o, b);
                merged = true;
            } else {
                out.push(b);
            }
        }
        boxes = out;
        if !merged {
            return boxes;
        }
    }
}

fn word_box(w: &WordBox) -> FigureBox {
    FigureBox {
        x0: f64::from(w.x),
        y0: f64::from(w.y),
        x1: f64::from(w.x + w.w),
        y1: f64::from(w.y + w.h),
    }
}

/// Pads, clamps, orders (top to bottom, left to right) and caps boxes.
fn finish(boxes: Vec<FigureBox>) -> Vec<FigureBox> {
    let mut out: Vec<FigureBox> = boxes
        .into_iter()
        .filter_map(|b| {
            FigureBox {
                x0: b.x0 - PAD,
                y0: b.y0 - PAD,
                x1: b.x1 + PAD,
                y1: b.y1 + PAD,
            }
            .clamped()
        })
        .collect();
    out.sort_by(|a, b| a.y0.total_cmp(&b.y0).then(a.x0.total_cmp(&b.x0)));
    out.truncate(MAX_FIGURES_PER_PAGE);
    out
}

/// The figures of a born-digital page from its image boxes and word boxes
/// (see the module docs).
pub fn figure_boxes(images: &[FigureBox], words: &[WordBox]) -> Vec<FigureBox> {
    let mut boxes = Vec::new();
    for &img in images {
        let (w, h) = (img.x1 - img.x0, img.y1 - img.y0);
        if w < MIN_SIDE || h < MIN_SIDE {
            continue;
        }
        if img.area() >= BACKGROUND_AREA && words.len() >= BACKGROUND_WORDS {
            continue;
        }
        let mut b = img;
        if w <= ICON_SIDE && h <= ICON_SIDE {
            // The words on the icon's line, to its right.
            let (top, bottom) = (img.y0 - 0.25 * h, img.y1 + 0.25 * h);
            for wb in words.iter().map(word_box) {
                let mid = (wb.y0 + wb.y1) / 2.0;
                if mid >= top
                    && mid <= bottom
                    && wb.x0 >= img.x1 - 0.002
                    && wb.x0 <= img.x1 + ICON_REACH
                {
                    b = union(b, wb);
                }
            }
        }
        boxes.push(b);
    }
    finish(merge(boxes, MERGE_GAP))
}

/// Grid cells across the width of a scanned page.
const GRID_COLS: u32 = 48;
/// A cell with this share of dark pixels has ink.
const INK_SHARE: f64 = 0.015;
/// Pixels darker than this are ink.
const INK_LEVEL: u8 = 150;
/// Smallest region kept: area (fraction of the page) and sides.
const MIN_REGION_AREA: f64 = 0.01;
const MIN_REGION_W: f64 = 0.06;
const MIN_REGION_H: f64 = 0.04;

/// The figures of a scanned page: regions with ink but no OCR'd words (see
/// the module docs). `gray` is the page rendered small (about 100 dpi is
/// plenty); `words` are its OCR word boxes.
pub fn scan_boxes(gray: &GrayImage, words: &[WordBox]) -> Vec<FigureBox> {
    let (iw, ih) = (gray.width(), gray.height());
    if iw < GRID_COLS || ih < 8 {
        return Vec::new();
    }
    let cols = GRID_COLS as usize;
    let cell = f64::from(iw) / f64::from(GRID_COLS);
    let rows = ((f64::from(ih) / cell).round() as usize).max(1);
    let (cw, rh) = (1.0 / cols as f64, 1.0 / rows as f64);
    // Ink per cell.
    let mut ink = vec![false; cols * rows];
    for r in 0..rows {
        let y0 = (r as f64 * rh * f64::from(ih)) as u32;
        let y1 = (((r + 1) as f64 * rh * f64::from(ih)) as u32).min(ih);
        for c in 0..cols {
            let x0 = (c as f64 * cw * f64::from(iw)) as u32;
            let x1 = (((c + 1) as f64 * cw * f64::from(iw)) as u32).min(iw);
            let mut dark = 0u32;
            let mut all = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    all += 1;
                    if gray.get_pixel(x, y).0[0] < INK_LEVEL {
                        dark += 1;
                    }
                }
            }
            ink[r * cols + c] = all > 0 && f64::from(dark) / f64::from(all) >= INK_SHARE;
        }
    }
    // Cells covered by words (with a margin) are text.
    for wb in words.iter().map(word_box) {
        let m = 0.004;
        let c0 = (((wb.x0 - m) / cw).floor().max(0.0)) as usize;
        let c1 = ((((wb.x1 + m) / cw).ceil()) as usize).min(cols);
        let r0 = (((wb.y0 - m) / rh).floor().max(0.0)) as usize;
        let r1 = ((((wb.y1 + m) / rh).ceil()) as usize).min(rows);
        for r in r0..r1 {
            for c in c0..c1 {
                ink[r * cols + c] = false;
            }
        }
    }
    // Regions: cells joined across gaps of one cell.
    let mut seen = vec![false; cols * rows];
    let mut boxes = Vec::new();
    for start in 0..ink.len() {
        if !ink[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let (mut c0, mut c1, mut r0, mut r1) = (cols, 0, rows, 0);
        let mut n = 0usize;
        while let Some(i) = stack.pop() {
            n += 1;
            let (r, c) = (i / cols, i % cols);
            c0 = c0.min(c);
            c1 = c1.max(c + 1);
            r0 = r0.min(r);
            r1 = r1.max(r + 1);
            for dr in -2i64..=2 {
                for dc in -2i64..=2 {
                    let (rr, cc) = (r as i64 + dr, c as i64 + dc);
                    if rr < 0 || cc < 0 || rr >= rows as i64 || cc >= cols as i64 {
                        continue;
                    }
                    let j = rr as usize * cols + cc as usize;
                    if ink[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let b = FigureBox {
            x0: c0 as f64 * cw,
            y0: r0 as f64 * rh,
            x1: c1 as f64 * cw,
            y1: r1 as f64 * rh,
        };
        if n >= 6
            && b.area() >= MIN_REGION_AREA
            && b.x1 - b.x0 >= MIN_REGION_W
            && b.y1 - b.y0 >= MIN_REGION_H
        {
            boxes.push(b);
        }
    }
    finish(merge(boxes, MERGE_GAP))
}

/// What detection needs to know about a page.
#[derive(Debug, Clone, Copy)]
pub struct PageInfo<'a> {
    /// The document is a picture (photo or scanned note).
    pub photo: bool,
    /// The page's text came from OCR.
    pub ocr: bool,
    pub words: &'a [WordBox],
}

/// Resolution scanned pages are rendered at for [`scan_boxes`].
const SCAN_DPI: f32 = 60.0;

/// The figures of page `index` of an open document (see the module docs).
pub fn detect(
    doc: &crate::pdf::Doc,
    index: usize,
    page: PageInfo<'_>,
) -> Result<Vec<NewFigure>, IngestError> {
    if page.photo {
        return Ok(vec![NewFigure {
            kind: FigureKind::Photo,
            bbox: FigureBox {
                x0: 0.0,
                y0: 0.0,
                x1: 1.0,
                y1: 1.0,
            },
        }]);
    }
    if page.ocr {
        let gray = doc.render_gray(index, SCAN_DPI)?;
        return Ok(scan_boxes(&gray, page.words)
            .into_iter()
            .map(|bbox| NewFigure {
                kind: FigureKind::Region,
                bbox,
            })
            .collect());
    }
    let images = doc.image_boxes(index)?;
    Ok(figure_boxes(&images, page.words)
        .into_iter()
        .map(|bbox| NewFigure {
            kind: FigureKind::Image,
            bbox,
        })
        .collect())
}

/// Default longest side (pixels) of an image sent to a vision model.
pub const DEFAULT_VISION_SIDE: u32 = 1024;
/// Smallest and largest configurable longest side.
pub const MIN_VISION_SIDE: u32 = 256;
pub const MAX_VISION_SIDE: u32 = 4096;
/// JPEG quality of images sent out.
const JPEG_QUALITY: u8 = 85;

/// `img` as a baseline JPEG from its raw RGB pixels, scaled down (never
/// up) to fit `max_side` × `max_side`. Only pixels survive: no EXIF, XMP,
/// IPTC, comment or ICC profile is written.
pub fn vision_jpeg(img: &DynamicImage, max_side: u32) -> Result<Vec<u8>, IngestError> {
    let max_side = max_side.clamp(MIN_VISION_SIDE, MAX_VISION_SIDE);
    let mut rgb: RgbImage = img.to_rgb8();
    if rgb.width() > max_side || rgb.height() > max_side {
        rgb = DynamicImage::ImageRgb8(rgb)
            .resize(max_side, max_side, image::imageops::FilterType::Triangle)
            .to_rgb8();
    }
    let mut out = Cursor::new(Vec::new());
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    rgb.write_with_encoder(enc)
        .map_err(|e| IngestError::Image(e.to_string()))?;
    Ok(out.into_inner())
}

/// Decodes untrusted image bytes (bounded by [`crate::imagewrap::limits`]).
pub fn decode(bytes: &[u8]) -> Result<DynamicImage, IngestError> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(IngestError::Io)?;
    reader.limits(crate::imagewrap::limits());
    if reader.format().is_none() {
        return Err(IngestError::Image("unknown image format".into()));
    }
    reader
        .decode()
        .map_err(|e| IngestError::Image(e.to_string()))
}

/// The format of encoded image bytes, if known.
pub fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    image::guess_format(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wb(t: &str, x: f32, y: f32, w: f32, h: f32) -> WordBox {
        WordBox {
            text: t.into(),
            x,
            y,
            w,
            h,
        }
    }

    fn fb(x0: f64, y0: f64, x1: f64, y1: f64) -> FigureBox {
        FigureBox { x0, y0, x1, y1 }
    }

    #[test]
    fn specks_and_backgrounds_are_no_figures() {
        let words: Vec<WordBox> = (0..60)
            .map(|i| wb("word", 0.1, 0.1 + i as f32 * 0.012, 0.1, 0.01))
            .collect();
        assert!(figure_boxes(&[fb(0.0, 0.0, 1.0, 1.0)], &words).is_empty());
        assert!(figure_boxes(&[fb(0.5, 0.5, 0.51, 0.505)], &words).is_empty());
        // A full-page picture with a few labels is a figure.
        assert_eq!(
            figure_boxes(&[fb(0.0, 0.0, 1.0, 1.0)], &words[..3]).len(),
            1
        );
        assert!(figure_boxes(&[], &words).is_empty());
    }

    #[test]
    fn an_icon_takes_in_the_words_of_its_line() {
        let words = [
            wb("Super", 0.2, 0.3, 0.08, 0.015),
            wb("freeze", 0.29, 0.3, 0.09, 0.015),
            // Another line: not part of it.
            wb("Rinse", 0.2, 0.5, 0.08, 0.015),
        ];
        let icon = fb(0.12, 0.29, 0.17, 0.325);
        let out = figure_boxes(&[icon], &words);
        assert_eq!(out.len(), 1);
        let b = out[0];
        assert!(
            b.x0 < 0.12 && b.x1 > 0.38 && b.y0 < 0.29 && b.y1 < 0.34,
            "{b:?}"
        );
    }

    #[test]
    fn touching_images_merge_and_order_is_top_down() {
        let out = figure_boxes(
            &[
                fb(0.5, 0.6, 0.8, 0.8),
                fb(0.1, 0.1, 0.4, 0.3),
                fb(0.4, 0.1, 0.6, 0.3),
            ],
            &[],
        );
        assert_eq!(out.len(), 2);
        assert!((out[0].x0 - 0.096).abs() < 1e-9 && (out[0].x1 - 0.604).abs() < 1e-9);
        assert!(out[1].y0 > 0.5);
    }

    #[test]
    fn scan_regions_without_words_are_figures() {
        // A white page with a block of text lines (covered by words) and a
        // drawing (a filled circle and a frame) below them.
        let (w, h) = (480u32, 680u32);
        let mut img = GrayImage::from_pixel(w, h, image::Luma([255]));
        let mut words = Vec::new();
        for line in 0..5u32 {
            let y = 60 + line * 30;
            for x in 40..440 {
                for dy in 0..10 {
                    if (x / 7) % 2 == 0 {
                        img.put_pixel(x, y + dy, image::Luma([0]));
                    }
                }
            }
            words.push(wb(
                "text",
                40.0 / w as f32,
                y as f32 / h as f32,
                400.0 / w as f32,
                10.0 / h as f32,
            ));
        }
        // The drawing: x 120..360, y 330..570.
        for y in 330..570u32 {
            for x in 120..360u32 {
                let frame = !(124..356).contains(&x) || !(334..566).contains(&y);
                let (dx, dy) = (x as i64 - 240, y as i64 - 450);
                if frame || dx * dx + dy * dy < 60 * 60 {
                    img.put_pixel(x, y, image::Luma([20]));
                }
            }
        }
        let out = scan_boxes(&img, &words);
        assert_eq!(out.len(), 1, "{out:?}");
        let b = out[0];
        let tol = 0.03;
        assert!((b.x0 - 120.0 / 480.0).abs() < tol, "{b:?}");
        assert!((b.x1 - 360.0 / 480.0).abs() < tol, "{b:?}");
        assert!((b.y0 - 330.0 / 680.0).abs() < tol, "{b:?}");
        assert!((b.y1 - 570.0 / 680.0).abs() < tol, "{b:?}");
        // A page of text alone has none.
        let mut text_only = img.clone();
        for y in 300..680 {
            for x in 0..w {
                text_only.put_pixel(x, y, image::Luma([255]));
            }
        }
        assert!(scan_boxes(&text_only, &words).is_empty());
    }

    /// A JPEG with EXIF (with a GPS tag), XMP, a comment and an ICC
    /// profile segment spliced in after SOI.
    fn jpeg_with_metadata(w: u32, h: u32) -> Vec<u8> {
        let plain = crate::fixtures::sample_image_bytes(w, h, ImageFormat::Jpeg);
        let seg = |marker: u8, body: &[u8]| -> Vec<u8> {
            let len = u16::try_from(body.len() + 2).unwrap();
            let mut s = vec![0xFF, marker];
            s.extend_from_slice(&len.to_be_bytes());
            s.extend_from_slice(body);
            s
        };
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08".to_vec();
        exif.extend_from_slice(b"GPSLatitude 48.1371 SecretCamera-XYZ");
        let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        xmp.extend_from_slice(b"<x:xmpmeta>photographer=Jane Doe</x:xmpmeta>");
        let mut icc = b"ICC_PROFILE\0\x01\x01".to_vec();
        icc.extend_from_slice(&[0u8; 64]);
        let mut out = plain[..2].to_vec();
        out.extend(seg(0xE1, &exif));
        out.extend(seg(0xE1, &xmp));
        out.extend(seg(0xE2, &icc));
        out.extend(seg(0xFE, b"Comment: kitchen at Example Street 5"));
        out.extend_from_slice(&plain[2..]);
        out
    }

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn images_sent_out_are_scaled_and_hold_only_pixels() {
        let src = jpeg_with_metadata(2400, 1200);
        for needle in [
            &b"Exif"[..],
            b"GPSLatitude",
            b"http://ns.adobe.com/xap",
            b"ICC_PROFILE",
            b"Example Street",
        ] {
            assert!(contains(&src, needle), "fixture lacks {needle:?}");
        }
        let img = decode(&src).unwrap();
        assert_eq!((img.width(), img.height()), (2400, 1200));
        let out = vision_jpeg(&img, 800).unwrap();
        assert_eq!(format_of(&out), Some(ImageFormat::Jpeg));
        for needle in [
            &b"Exif"[..],
            b"GPSLatitude",
            b"SecretCamera",
            b"http://ns.adobe.com/xap",
            b"xmpmeta",
            b"ICC_PROFILE",
            b"Example Street",
            b"Jane Doe",
        ] {
            assert!(!contains(&out, needle), "{needle:?} left the server");
        }
        // Only the SOI, quantisation, frame, Huffman and scan segments (no
        // APPn or COM markers but the encoder's own JFIF APP0).
        let mut i = 2;
        while i + 4 <= out.len() && out[i] == 0xFF {
            let marker = out[i + 1];
            assert!(
                marker == 0xE0 || !(0xE1..=0xEF).contains(&marker) && marker != 0xFE,
                "marker {marker:#x}"
            );
            if marker == 0xDA {
                break;
            }
            let len = usize::from(u16::from_be_bytes([out[i + 2], out[i + 3]]));
            i += 2 + len;
        }
        let back = decode(&out).unwrap();
        assert_eq!((back.width(), back.height()), (800, 400));
        // Never scaled up; the configured size is bounded.
        let small = vision_jpeg(&DynamicImage::new_rgb8(300, 200), 1024).unwrap();
        assert_eq!(decode(&small).unwrap().width(), 300);
        let capped = vision_jpeg(&DynamicImage::new_rgb8(9000, 100), 1_000_000).unwrap();
        assert_eq!(decode(&capped).unwrap().width(), MAX_VISION_SIDE);
        // PNG text chunks are dropped too.
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(40, 40)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let mut png = png.into_inner();
        let chunk = |kind: &[u8], body: &[u8]| -> Vec<u8> {
            let mut c = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(body);
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(body);
            c.extend_from_slice(&crc.sum().to_be_bytes());
            c
        };
        let text = chunk(b"tEXt", b"Author\0Jane Doe");
        png.splice(33..33, text);
        let out = vision_jpeg(&decode(&png).unwrap(), 512).unwrap();
        assert!(!contains(&out, b"Jane Doe"));
    }
}
