//! Printable QR sticker sheets. Each sticker shows a QR code that
//! encodes `<public base URL>/go/<code>` (nothing else, so the sticker can be
//! re-pointed and never depends on a third-party domain), the code itself in
//! large letters, and a caption (device name, pinned page title).
//!
//! Layouts:
//! - [`Layout::AveryL7160`]: A4 sheet, 3 × 7 labels of 63.5 × 38.1 mm (also
//!   Herma 4677 / Zweckform L7160 compatibles). Printing can start at any
//!   position, so a partly used sheet can be fed again.
//! - [`Layout::BrotherQl62`]: one 62 × 29 mm label per page (Brother QL
//!   DK-11209 die-cut, or the 62 mm continuous roll cut at 29 mm). Brother
//!   QL printers leave about 1.5–3 mm unprinted at the edges, so text keeps
//!   3 mm off the right edge.
//!
//! QR parameters: error correction **Q** (recovers ~25% damage: grease,
//! scratches, a curved surface), falling back to **M** (~15%) only when Q
//! would make the modules smaller than [`MIN_MODULE_MM`]; a 4-module quiet
//! zone. With a typical base URL (version 3–4, 29–33 modules) the modules
//! are 0.65–0.85 mm, which phone cameras resolve from arm's length (scan
//! distance is roughly ten times the code width: ~30 cm for a 31 mm code).
//! An address too long for 0.5 mm modules is refused rather than printed
//! unreadably small.
//!
//! The code is drawn as vector rectangles (crisp at any printer resolution,
//! no image smoothing); text uses the PDF base fonts (Helvetica) in
//! WinAnsi encoding, which covers Western and Central European captions but
//! prints Greek, Cyrillic, CJK and other characters as `?`
//! ([`pdfwrite::printable`](crate::pdfwrite::printable); the UI warns before
//! printing such a caption). Captions wrap at spaces; a word longer than a
//! line is hyphenated.

use qrcode::{Color, EcLevel, QrCode};

use crate::pdfwrite::{Document, Item, Page, text_width};

/// Smallest printed QR module (mm) we accept.
pub const MIN_MODULE_MM: f32 = 0.5;
/// Quiet zone around the code, in modules (the QR specification's 4).
pub const QUIET_ZONE: usize = 4;

const PT_PER_MM: f32 = 72.0 / 25.4;

fn pt(mm: f32) -> f32 {
    mm * PT_PER_MM
}

/// A sticker layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    AveryL7160,
    BrotherQl62,
}

/// Geometry of a layout, in millimetres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub page_w: f32,
    pub page_h: f32,
    pub cols: usize,
    pub rows: usize,
    pub label_w: f32,
    pub label_h: f32,
    /// Left and top edge of the first label.
    pub left: f32,
    pub top: f32,
    /// Distance between the left (top) edges of neighbouring labels.
    pub pitch_x: f32,
    pub pitch_y: f32,
    /// Inner margin of a label (printers cannot print to the very edge).
    pub margin: f32,
    /// Inner margin at the right edge (wider where printers need it).
    pub margin_right: f32,
}

impl Layout {
    /// Parses the API name (`avery-l7160`, `brother-ql-62`).
    pub fn parse(s: &str) -> Option<Layout> {
        match s {
            "avery-l7160" => Some(Layout::AveryL7160),
            "brother-ql-62" => Some(Layout::BrotherQl62),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Layout::AveryL7160 => "avery-l7160",
            Layout::BrotherQl62 => "brother-ql-62",
        }
    }

    pub fn geometry(self) -> Geometry {
        match self {
            Layout::AveryL7160 => Geometry {
                page_w: 210.0,
                page_h: 297.0,
                cols: 3,
                rows: 7,
                label_w: 63.5,
                label_h: 38.1,
                left: 7.25,
                top: 15.15,
                pitch_x: 66.0,
                pitch_y: 38.1,
                margin: 2.0,
                margin_right: 2.0,
            },
            Layout::BrotherQl62 => Geometry {
                page_w: 62.0,
                page_h: 29.0,
                cols: 1,
                rows: 1,
                label_w: 62.0,
                label_h: 29.0,
                left: 0.0,
                top: 0.0,
                pitch_x: 62.0,
                pitch_y: 29.0,
                margin: 1.5,
                margin_right: 3.0,
            },
        }
    }

    /// Labels per page.
    pub fn per_page(self) -> usize {
        let g = self.geometry();
        g.cols * g.rows
    }
}

/// One sticker to print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sticker {
    /// The human-readable code, e.g. `7K2Q`.
    pub code: String,
    /// What the QR encodes: `<base>/go/<code>`.
    pub url: String,
    /// Text under the code (may be empty).
    pub caption: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LabelError {
    #[error("nothing to print")]
    Empty,
    #[error("the start position must be between 1 and {0}")]
    BadStart(usize),
    #[error(
        "the address is too long to print a scannable QR code on this label; use a shorter public address"
    )]
    TooLong,
}

/// The QR code chosen for `url` in a square of `side_mm` (quiet zone
/// included): its error correction level and the module size in mm.
pub fn choose_qr(url: &str, side_mm: f32) -> Result<(QrCode, EcLevel, f32), LabelError> {
    for ec in [EcLevel::Q, EcLevel::M] {
        let Ok(code) = QrCode::with_error_correction_level(url.as_bytes(), ec) else {
            continue;
        };
        let module = side_mm / (code.width() + 2 * QUIET_ZONE) as f32;
        if module >= MIN_MODULE_MM {
            return Ok((code, ec, module));
        }
    }
    Err(LabelError::TooLong)
}

/// The dark modules of `code` as rectangles (horizontal runs merged), for a
/// code whose top-left module corner is at `(x, top)` (PDF points, y up).
pub fn qr_rects(code: &QrCode, x: f32, top: f32, module: f32) -> Vec<[f32; 4]> {
    let w = code.width();
    let colors = code.to_colors();
    let mut rects = Vec::new();
    for row in 0..w {
        let mut col = 0;
        while col < w {
            if colors[row * w + col] == Color::Dark {
                let start = col;
                while col < w && colors[row * w + col] == Color::Dark {
                    col += 1;
                }
                rects.push([
                    x + start as f32 * module,
                    top - (row + 1) as f32 * module,
                    (col - start) as f32 * module,
                    module,
                ]);
            } else {
                col += 1;
            }
        }
    }
    rects
}

/// Shortens `text` with an ellipsis to fit `width` points.
fn fit(text: &str, size: f32, bold: bool, width: f32) -> String {
    if text_width(text, size, bold) <= width {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let s: String = chars.iter().collect::<String>().trim_end().to_owned() + "…";
        if text_width(&s, size, bold) <= width {
            return s;
        }
    }
    String::new()
}

/// Word-wraps `text` into at most `max_lines` lines of `width` points; the
/// last line ends with an ellipsis when text is left over. Words longer than
/// a line are hyphenated (broken where the line is full, with a `-`).
fn wrap(text: &str, size: f32, width: f32, max_lines: usize) -> Vec<String> {
    // Pieces that each fit on a line: words, long words split up.
    let mut pieces = Vec::new();
    for word in text.split_whitespace() {
        if text_width(word, size, false) <= width {
            pieces.push(word.to_owned());
            continue;
        }
        // Each broken-off part, hyphen included, fits on a line.
        let mut head = String::new();
        for c in word.chars() {
            let next = format!("{head}{c}-");
            if !head.is_empty() && text_width(&next, size, false) > width {
                // Never end a part on a hyphen already in the word.
                let hyphen = if head.ends_with('-') { "" } else { "-" };
                pieces.push(format!("{head}{hyphen}"));
                head = c.to_string();
            } else {
                head.push(c);
            }
        }
        pieces.push(head);
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for p in pieces {
        let candidate = if current.is_empty() {
            p.clone()
        } else {
            format!("{current} {p}")
        };
        if text_width(&candidate, size, false) <= width {
            current = candidate;
        } else {
            lines.push(std::mem::replace(&mut current, p));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.pop() {
            lines.push(fit(&format!("{last}…"), size, false, width));
        }
    }
    lines
}

/// The URL as printed for people to type: without the scheme.
fn display_url(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

/// Draws one sticker whose label rectangle has its top-left corner at
/// `(x0, y0)` (PDF points, y up).
fn draw(page: &mut Page, g: &Geometry, s: &Sticker, x0: f32, y0: f32) -> Result<(), LabelError> {
    let margin = pt(g.margin);
    // The code fills the label height up to 30 mm; wider labels keep the
    // rest for text.
    let side = (pt(g.label_h) - 2.0 * margin).min(pt(30.0));
    let (code, _, module_mm) = choose_qr(&s.url, side / PT_PER_MM)?;
    let module = pt(module_mm);
    let qz = QUIET_ZONE as f32 * module;
    // Vertically centred in the label.
    let qr_left = x0 + margin + qz;
    let qr_top = y0 - (pt(g.label_h) - side) / 2.0 - qz;
    page.items
        .push(Item::Rects(qr_rects(&code, qr_left, qr_top, module)));

    // Text column right of the code (the quiet zone is the gap).
    let tx = x0 + margin + side;
    let tw = (x0 + pt(g.label_w) - pt(g.margin_right)) - tx;
    let code_size = 17.0;
    let mut y = y0 - margin - qz.min(pt(2.0)) - code_size * 0.75;
    page.items.push(Item::Text {
        x: tx,
        y,
        size: code_size,
        bold: true,
        text: fit(&s.code, code_size, true, tw),
    });
    y -= code_size * 0.25;
    let cap_size = 8.0;
    let url_size = 5.5;
    // Lines that fit between the code and the URL line at the bottom.
    let bottom = y0 - pt(g.label_h) + margin + qz.min(pt(2.0));
    let room = y - (bottom + url_size * 1.6);
    let max_lines = ((room / (cap_size * 1.15)).floor().max(0.0) as usize).min(3);
    for line in wrap(&s.caption, cap_size, tw, max_lines) {
        y -= cap_size * 1.15;
        page.items.push(Item::Text {
            x: tx,
            y,
            size: cap_size,
            bold: false,
            text: line,
        });
    }
    let url = display_url(&s.url);
    if text_width(url, url_size, false) <= tw {
        page.items.push(Item::Text {
            x: tx,
            y: bottom,
            size: url_size,
            bold: false,
            text: url.to_owned(),
        });
    }
    Ok(())
}

/// Renders stickers as a PDF. `start` is the 1-based position of the first
/// sticker on the first sheet (row by row), so a partly used sheet can be
/// reused; later stickers continue on new sheets.
pub fn render(stickers: &[Sticker], layout: Layout, start: usize) -> Result<Vec<u8>, LabelError> {
    if stickers.is_empty() {
        return Err(LabelError::Empty);
    }
    let per_page = layout.per_page();
    if start == 0 || start > per_page {
        return Err(LabelError::BadStart(per_page));
    }
    let g = layout.geometry();
    let mut pages: Vec<Page> = Vec::new();
    for (i, s) in stickers.iter().enumerate() {
        let slot = start - 1 + i;
        let (page_no, pos) = (slot / per_page, slot % per_page);
        if pages.len() <= page_no {
            pages.push(Page {
                width: pt(g.page_w),
                height: pt(g.page_h),
                rotate: 0,
                crop: None,
                items: Vec::new(),
            });
        }
        let (col, row) = (pos % g.cols, pos / g.cols);
        let x0 = pt(g.left + col as f32 * g.pitch_x);
        let y0 = pt(g.page_h - g.top - row as f32 * g.pitch_y);
        draw(&mut pages[page_no], &g, s, x0, y0)?;
    }
    let doc = Document {
        pages,
        bookmarks: Vec::new(),
        info: vec![
            ("Title".into(), "Manual Hive stickers".into()),
            ("Creator".into(), "Manual Hive".into()),
        ],
    };
    Ok(doc.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sticker(code: &str, caption: &str) -> Sticker {
        Sticker {
            code: code.into(),
            url: format!("https://manuals.example.net/go/{code}"),
            caption: caption.into(),
        }
    }

    #[test]
    fn geometry_fits_the_page() {
        for layout in [Layout::AveryL7160, Layout::BrotherQl62] {
            let g = layout.geometry();
            let right = g.left + (g.cols - 1) as f32 * g.pitch_x + g.label_w;
            let bottom = g.top + (g.rows - 1) as f32 * g.pitch_y + g.label_h;
            assert!(right <= g.page_w + 0.01, "{layout:?}");
            assert!(bottom <= g.page_h + 0.01, "{layout:?}");
            assert_eq!(Layout::parse(layout.name()), Some(layout));
        }
        assert_eq!(Layout::AveryL7160.per_page(), 21);
        assert_eq!(Layout::parse("letter"), None);
    }

    #[test]
    fn qr_choice_prefers_q_and_keeps_modules_large() {
        let (code, ec, module) = choose_qr("https://manuals.example.net/go/7K2Q", 25.0).unwrap();
        assert_eq!(ec, EcLevel::Q);
        assert!(module >= 0.6, "{module}");
        assert!(code.width() <= 33);
        // A long address falls back to M, then is refused.
        let long = format!("https://{}.example.net/go/7K2Q", "a".repeat(120));
        let (_, ec, module) = choose_qr(&long, 30.0).unwrap();
        assert_eq!(ec, EcLevel::M);
        assert!(module >= MIN_MODULE_MM);
        let huge = format!("https://{}.example.net/go/7K2Q", "a".repeat(400));
        assert!(matches!(choose_qr(&huge, 30.0), Err(LabelError::TooLong)));
    }

    #[test]
    fn wraps_and_fits_captions() {
        assert_eq!(wrap("Dishwasher", 8.0, 80.0, 3), ["Dishwasher"]);
        let lines = wrap(
            "Washing machine in the basement · Error codes and what they mean for you",
            8.0,
            78.0,
            3,
        );
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| text_width(l, 8.0, false) <= 78.0));
        assert!(lines[2].ends_with('…'), "{lines:?}");
        let broken = wrap("Waschmaschinenbedienungsanleitungsseite", 8.0, 50.0, 2);
        assert_eq!(broken.len(), 2);
        assert!(broken.iter().all(|l| text_width(l, 8.0, false) <= 50.0));
        assert!(broken[0].ends_with('-'), "{broken:?}");
        assert!(broken[1].ends_with('…'), "{broken:?}");
        // All parts of a long word are hyphenated except the last, and the
        // letters are all kept.
        let all = wrap("Oven Waschmaschinenbedienungsanleitungsseite", 8.0, 50.0, 9);
        assert_eq!(all[0], "Oven");
        let (last, parts) = all[1..].split_last().unwrap();
        assert!(parts.iter().all(|l| l.ends_with('-')), "{all:?}");
        assert!(!last.ends_with('-'));
        let joined: String = all[1..].iter().map(|l| l.trim_end_matches('-')).collect();
        assert_eq!(joined, "Waschmaschinenbedienungsanleitungsseite");
        assert!(all.iter().all(|l| text_width(l, 8.0, false) <= 50.0));
        // A word with its own hyphen is not given a second one.
        let own = wrap("Bosch-SMV4HCX48E-Geschirrspüler", 8.0, 30.0, 9);
        assert!(own.iter().all(|l| !l.ends_with("--")), "{own:?}");
        assert!(wrap("anything", 8.0, 50.0, 0).is_empty());
        assert_eq!(fit("ABCDEF", 17.0, true, 42.0), "AB…");
    }

    #[test]
    fn everything_stays_inside_the_printable_area() {
        for layout in [Layout::AveryL7160, Layout::BrotherQl62] {
            let g = layout.geometry();
            let mut page = Page {
                width: pt(g.page_w),
                height: pt(g.page_h),
                rotate: 0,
                crop: None,
                items: Vec::new(),
            };
            let s = sticker(
                "M3N4P",
                "Waschmaschine im Keller · Fehlercodes und Entkalkungsprogramm",
            );
            draw(&mut page, &g, &s, 0.0, pt(g.label_h)).unwrap();
            let (left, right) = (pt(g.margin) - 0.01, pt(g.label_w - g.margin_right) + 0.01);
            let mut texts = 0;
            for item in &page.items {
                match item {
                    Item::Text {
                        x,
                        size,
                        bold,
                        text,
                        ..
                    } => {
                        texts += 1;
                        let end = x + text_width(text, *size, *bold);
                        assert!(
                            *x >= left && end <= right,
                            "{layout:?} {text:?} ends at {end}"
                        );
                    }
                    Item::Rects(rects) => {
                        for [x, _, w, _] in rects {
                            assert!(*x >= left && x + w <= right, "{layout:?} QR");
                        }
                    }
                    Item::Image { .. } => unreachable!(),
                }
            }
            assert!(texts >= 3, "{layout:?}: code, caption and URL");
        }
        assert_eq!(Layout::BrotherQl62.geometry().margin_right, 3.0);
    }

    #[test]
    fn renders_pages_from_the_start_position() {
        let many: Vec<Sticker> = (0..5)
            .map(|i| sticker(&format!("AB{i}D"), "Oven"))
            .collect();
        let pdf = render(&many, Layout::AveryL7160, 19).unwrap();
        let s = String::from_utf8_lossy(&pdf);
        // Positions 19, 20, 21 on sheet 1; two more on sheet 2.
        assert!(s.contains("/Count 2"));
        assert!(s.contains("(AB0D) Tj") && s.contains("(AB4D) Tj"));
        assert!(s.contains("(manuals.example.net/go/AB0D) Tj"));
        assert_eq!(
            render(&many, Layout::AveryL7160, 22).unwrap_err(),
            LabelError::BadStart(21)
        );
        assert_eq!(
            render(&[], Layout::AveryL7160, 1).unwrap_err(),
            LabelError::Empty
        );
        let roll = render(&many[..2], Layout::BrotherQl62, 1).unwrap();
        assert!(String::from_utf8_lossy(&roll).contains("/Count 2"));
    }
}
