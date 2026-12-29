//! Test fixtures generated in code (no binary files in the repository):
//! a small multilingual manual with bookmarks and an error-code table, an
//! image-only ("scanned") page, rotated pages and sample images.
//!
//! Used by the ingest and server tests, including OCR ([`scan`],
//! [`ocr_document`]), language detection ([`languages_pdf`]) and code
//! extraction ([`CODES_TEXT`]).

use std::io::Cursor;

use image::{DynamicImage, ImageFormat};

use crate::IngestError;
use crate::pdfwrite::{Bookmark, ColorSpace, Document, Image, ImageFilter, Item, Page};

/// Number of pages of [`manual_pdf`].
pub const MANUAL_PAGES: usize = 3;
/// Title in the document information of [`manual_pdf`].
pub const MANUAL_TITLE: &str = "WM-1000 Manual";

/// Error codes printed on page 2 of [`manual_pdf`], with their German text.
pub const MANUAL_CODES: &[(&str, &str)] = &[
    ("E01", "Wasserzulauf gestört – Wasserhahn öffnen"),
    ("E24", "Pumpe blockiert – Flusensieb reinigen"),
    ("F05", "Türverriegelung defekt"),
    ("H32", "Heizung prüfen"),
];

/// Bookmarks of [`manual_pdf`] as `(level, title, 1-based page)`.
pub const MANUAL_TOC: &[(usize, &str, usize)] = &[
    (0, "Introduction", 1),
    (1, "Operating instructions", 1),
    (0, "Fehlercodes", 2),
    (1, "E-Codes", 2),
    (0, "Sécurité", 3),
];

/// The document behind [`manual_pdf`]: page 1 English, page 2 German with an
/// error-code table, page 3 French; bookmarks per [`MANUAL_TOC`].
pub fn manual_document() -> Document {
    let p1 = Page::a4()
        .heading(72.0, 760.0, 22.0, "Washing Machine WM-1000")
        .heading(72.0, 720.0, 16.0, "Operating instructions")
        .text(
            72.0,
            690.0,
            12.0,
            "Read these instructions before using the appliance.",
        )
        .text(72.0, 672.0, 12.0, "Keep the manual for future reference.")
        .text(72.0, 640.0, 12.0, "Select a programme and press Start.");
    let mut p2 = Page::a4()
        .heading(72.0, 760.0, 22.0, "Fehlercodes")
        .text(
            72.0,
            730.0,
            12.0,
            "Bei einer Störung zeigt das Display einen Code an.",
        )
        .heading(72.0, 700.0, 12.0, "Code")
        .heading(140.0, 700.0, 12.0, "Bedeutung");
    for (i, (code, text)) in MANUAL_CODES.iter().enumerate() {
        let y = 680.0 - 20.0 * i as f32;
        p2 = p2.text(72.0, y, 12.0, code).text(140.0, y, 12.0, text);
    }
    let p3 = Page::a4()
        .heading(72.0, 760.0, 22.0, "Consignes de sécurité")
        .text(
            72.0,
            730.0,
            12.0,
            "Débranchez l'appareil avant le nettoyage.",
        )
        .text(
            72.0,
            712.0,
            12.0,
            "Ne laissez pas les enfants jouer avec l'appareil.",
        );
    Document {
        pages: vec![p1, p2, p3],
        bookmarks: MANUAL_TOC
            .iter()
            .map(|&(level, title, page)| Bookmark {
                level,
                title: title.into(),
                page: page - 1,
            })
            .collect(),
        info: vec![
            ("Title".into(), MANUAL_TITLE.into()),
            ("Author".into(), "Manual Hive fixtures".into()),
        ],
    }
}

/// A 3-page multilingual manual PDF (see [`manual_document`]).
pub fn manual_pdf() -> Vec<u8> {
    manual_document().to_bytes()
}

/// A PDF with `n` pages, each reading "Page <k> of <n>".
pub fn numbered_pdf(n: usize) -> Vec<u8> {
    Document {
        pages: (1..=n)
            .map(|k| Page::a4().text(72.0, 760.0, 14.0, &format!("Page {k} of {n}")))
            .collect(),
        ..Default::default()
    }
    .to_bytes()
}

/// A one-page PDF whose page has `/Rotate 90`, with the word "Rotated" near
/// the top-left corner of the unrotated page (which is the top-right corner
/// as displayed).
pub fn rotated_pdf() -> Vec<u8> {
    let mut page = Page::a4().text(40.0, 800.0, 14.0, "Rotated");
    page.rotate = 90;
    Document {
        pages: vec![page],
        ..Default::default()
    }
    .to_bytes()
}

/// A PDF whose single page is an image of page 2 of [`manual_pdf`] (the
/// error-code table, German) rendered at `dpi` — no text layer, as from a
/// scanner. Needs PDFium to rasterise.
pub fn scanned_pdf(dpi: f32) -> Result<Vec<u8>, IngestError> {
    scan(&manual_pdf(), 1, dpi)
}

/// The sentence printed on [`ocr_document`].
pub const OCR_SENTENCE: &str = "Error F05 drain blocked";
/// Position of [`OCR_SENTENCE`] on [`ocr_document`]: left edge and
/// baseline in points from the bottom-left, font size.
pub const OCR_SENTENCE_AT: (f32, f32, f32) = (72.0, 700.0, 28.0);

/// A one-page A4 document (with a text layer) reading [`OCR_SENTENCE`] in
/// large type, plus an English instruction line. Rasterise it with
/// [`scan`] for OCR tests.
pub fn ocr_document() -> Document {
    let (x, y, size) = OCR_SENTENCE_AT;
    Document {
        pages: vec![Page::a4().heading(x, y, size, OCR_SENTENCE).text(
            x,
            640.0,
            16.0,
            "Clean the pump filter and restart the programme.",
        )],
        ..Default::default()
    }
}

/// Rasterises page `index` (0-based) of `pdf` at `dpi` into a new one-page
/// PDF that only holds the image — a "scanned" page without a text layer.
/// Needs PDFium.
pub fn scan(pdf: &[u8], index: usize, dpi: f32) -> Result<Vec<u8>, IngestError> {
    Ok(Document {
        pages: vec![scan_page(pdf, index, dpi)?],
        ..Default::default()
    }
    .to_bytes())
}

/// Page `index` (0-based) of `pdf` rasterised at `dpi` as an image-only
/// page (no text layer), to combine with other pages. Needs PDFium.
pub fn scan_page(pdf: &[u8], index: usize, dpi: f32) -> Result<Page, IngestError> {
    let engine = crate::pdf::engine()?;
    let (gray, (pw, ph)) = {
        let doc = engine.open_bytes(pdf.to_vec())?;
        (doc.render_gray(index, dpi)?, doc.page_size(index)?)
    };
    let (w, h) = (gray.width(), gray.height());
    Ok(Page {
        width: pw as f32,
        height: ph as f32,
        rotate: 0,
        crop: None,
        items: vec![Item::Image {
            x: 0.0,
            y: 0.0,
            w: pw as f32,
            h: ph as f32,
            image: Image {
                width: w,
                height: h,
                color: ColorSpace::Gray,
                filter: ImageFilter::Flate,
                data: gray.into_raw(),
            },
        }],
    })
}

/// One row of an error-code table in [`code_table_document`]: 1-based page,
/// code as printed, meaning, and the remedy as printed line by line.
pub type CodeRow = (i64, &'static str, &'static str, &'static [&'static str]);

/// The rows of the error-code tables in [`code_table_document`]: page 2
/// English (three columns, multi-line remedies), page 3 German, page 4 an
/// English table that is only an image (OCR).
pub const CODE_TABLE_ROWS: &[CodeRow] = &[
    (
        2,
        "E01",
        "Water supply fault",
        &["Open the water tap fully."],
    ),
    (
        2,
        "E09",
        "Heating element fault",
        &["Switch off and call", "customer service."],
    ),
    (
        2,
        "E15",
        "Water protection triggered",
        &["Unplug the appliance and", "check for leaks."],
    ),
    (
        2,
        "E2",
        "Door not closed",
        &["Close the door until it clicks."],
    ),
    (2, "E20", "Heater relay fault", &["Call customer service."]),
    (
        2,
        "E24",
        "Drain blocked",
        &["Clean the filters and the", "drain pump."],
    ),
    (
        2,
        "E25",
        "Drain pump blocked",
        &["Remove the pump cover and", "clear foreign objects."],
    ),
    (2, "Err 5", "Electronics fault", &["Restart the programme."]),
    (2, "F-03", "Door lock fault", &["Call customer service."]),
    (
        2,
        "H32",
        "Water too cold",
        &["Check the inlet temperature."],
    ),
    (
        3,
        "E01",
        "Wasserzulauf gestört",
        &["Wasserhahn ganz öffnen."],
    ),
    (
        3,
        "E09",
        "Heizung defekt",
        &["Gerät ausschalten und den", "Kundendienst rufen."],
    ),
    (
        3,
        "E15",
        "Wasserschutz ausgelöst",
        &["Netzstecker ziehen und", "auf Lecks prüfen."],
    ),
    (
        3,
        "E2",
        "Tür nicht geschlossen",
        &["Tür schließen, bis sie einrastet."],
    ),
    (3, "E20", "Heizrelais defekt", &["Kundendienst rufen."]),
    (
        3,
        "E24",
        "Ablauf verstopft",
        &["Siebe und Ablaufpumpe", "reinigen."],
    ),
    (
        3,
        "E25",
        "Ablaufpumpe blockiert",
        &["Pumpendeckel abnehmen und", "Fremdkörper entfernen."],
    ),
    (
        3,
        "Fehler 7",
        "Elektronikfehler",
        &["Programm neu starten."],
    ),
    (
        3,
        "F-03",
        "Türverriegelung defekt",
        &["Kundendienst rufen."],
    ),
    (3, "H32", "Wasser zu kalt", &["Zulauftemperatur prüfen."]),
    (4, "E31", "Salt container empty", &["Refill the salt."]),
    (4, "E40", "Rinse aid empty", &["Refill the rinse aid."]),
    (4, "E52", "Spray arm blocked", &["Clean the spray arms."]),
    (4, "E61", "Overheating", &["Let the appliance cool down."]),
];

/// Lines on page 1 of [`code_table_document`] that mention codes in prose
/// and must not become cards.
pub const CODE_TABLE_PROSE: &[&str] = &[
    "Press E to start the programme.",
    "If the display shows E24, clean the filters.",
    "Fix the panel with M6 x 20 screws; supply 230V 50Hz.",
    "E24 means that water cannot drain.",
];

/// An error-code table page: heading, column headers, then the rows of
/// `page` from [`CODE_TABLE_ROWS`] in three columns (code at 72 pt, meaning
/// at 130 pt, remedy at 330 pt), remedies over several lines.
fn code_table_page(page: i64, heading: &str, headers: [&str; 3], size: f32) -> Page {
    let line = size * 1.4;
    let mut p = Page::a4()
        .heading(72.0, 770.0, 20.0, heading)
        .heading(72.0, 735.0, size, headers[0])
        .heading(130.0, 735.0, size, headers[1])
        .heading(330.0, 735.0, size, headers[2]);
    let mut y = 735.0 - line * 1.6;
    for &(_, code, meaning, remedy) in CODE_TABLE_ROWS.iter().filter(|r| r.0 == page) {
        p = p.text(72.0, y, size, code).text(130.0, y, size, meaning);
        for (i, r) in remedy.iter().enumerate() {
            p = p.text(330.0, y - line * i as f32, size, r);
        }
        y -= line * (remedy.len() as f32) + line * 0.8;
    }
    p
}

/// A 4-page manual for code-card extraction: page 1 English prose that
/// mentions codes ([`CODE_TABLE_PROSE`]), pages 2–4 error-code tables
/// ([`CODE_TABLE_ROWS`]): English, German, and an English table rasterised
/// at 300 dpi (no text layer; OCR). Needs PDFium for the scanned page.
pub fn code_table_document() -> Result<Document, IngestError> {
    let mut p1 = Page::a4().heading(72.0, 770.0, 20.0, "Dishwasher DW-500");
    for (i, line) in CODE_TABLE_PROSE.iter().enumerate() {
        p1 = p1.text(72.0, 735.0 - 20.0 * i as f32, 12.0, line);
    }
    let p2 = code_table_page(2, "Error codes", ["Code", "Meaning", "Remedy"], 11.0);
    let p3 = code_table_page(3, "Fehlercodes", ["Code", "Bedeutung", "Abhilfe"], 11.0);
    let scan_src = Document {
        pages: vec![code_table_page(
            4,
            "More error codes",
            ["Code", "Meaning", "Remedy"],
            14.0,
        )],
        ..Default::default()
    };
    let p4 = scan_page(&scan_src.to_bytes(), 0, 300.0)?;
    Ok(Document {
        pages: vec![p1, p2, p3, p4],
        info: vec![("Title".into(), "DW-500 error codes".into())],
        ..Default::default()
    })
}

/// Expected language (ISO 639-1) per page of [`languages_pdf`]; `None` for
/// the blank page.
pub const LANGUAGES_MAP: &[Option<&str>] = &[
    Some("en"),
    Some("de"),
    Some("de"),
    Some("fr"),
    Some("fr"),
    None,
];

/// A 6-page PDF for language detection with household languages DE/EN/FR:
/// English, German, a German page too short to detect (only an error code
/// and a page number: it inherits from its neighbour), French, a short French
/// page, and a blank page. Expected result: [`LANGUAGES_MAP`]. The text also
/// holds the codes `E2`, `E24`, `Err 5` and `F-03` and words that are not
/// codes ([`CODES_TEXT`]).
pub fn languages_pdf() -> Vec<u8> {
    let en = Page::a4()
        .heading(72.0, 760.0, 18.0, "Troubleshooting")
        .text(
            72.0,
            730.0,
            12.0,
            "If the display shows E2, turn the appliance off and on again.",
        )
        .text(
            72.0,
            712.0,
            12.0,
            "Make sure the water tap is open and the hose is not kinked.",
        )
        .text(
            72.0,
            694.0,
            12.0,
            "Print the guide on A4 paper and keep it next to the machine.",
        );
    let de = Page::a4()
        .heading(72.0, 760.0, 18.0, "Störungen beheben")
        .text(
            72.0,
            730.0,
            12.0,
            "Zeigt das Display E24, ist die Pumpe blockiert.",
        )
        .text(
            72.0,
            712.0,
            12.0,
            "Reinigen Sie das Flusensieb und starten Sie das Programm neu.",
        )
        .text(
            72.0,
            694.0,
            12.0,
            "Bei Err 5 schalten Sie das Gerät aus und rufen den Kundendienst.",
        );
    let de_short = Page::a4()
        .text(72.0, 760.0, 12.0, "E24")
        .text(290.0, 40.0, 10.0, "3");
    let fr = Page::a4()
        .heading(72.0, 760.0, 18.0, "Dépannage")
        .text(
            72.0,
            730.0,
            12.0,
            "Si l'écran affiche F-03, la porte n'est pas bien fermée.",
        )
        .text(
            72.0,
            712.0,
            12.0,
            "Fermez la porte jusqu'au déclic et relancez le programme.",
        )
        .text(
            72.0,
            694.0,
            12.0,
            "Débranchez l'appareil avant de nettoyer le filtre de vidange.",
        );
    let fr_short = Page::a4().text(72.0, 760.0, 12.0, "Remarques");
    Document {
        pages: vec![en, de, de_short, fr, fr_short, Page::a4()],
        ..Default::default()
    }
    .to_bytes()
}

/// Fixture text with codes (`E2`, `E24`, `Err 5`, `F-03`) among words that
/// are not codes (`ON`, `TO`, `A4`, `230V`, `50Hz`, a page reference).
pub const CODES_TEXT: &str = "PRESS ON/OFF TO RESET. Code E2: no water. E24 = pump blocked. \
    Err 5 → call service. F-03: door open. Use A4 paper. Supply 230V 50Hz, see p. 12 or S. 4.";

/// The codes in [`CODES_TEXT`], as printed.
pub const CODES_IN_TEXT: &[&str] = &["E2", "E24", "Err 5", "F-03"];

/// A colourful test image (an "appliance label"): `w`×`h` pixels.
pub fn sample_image(w: u32, h: u32) -> DynamicImage {
    DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
        let border = x < 4 || y < 4 || x + 4 >= w || y + 4 >= h;
        if border {
            image::Rgb([20, 20, 20])
        } else {
            image::Rgb([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 200])
        }
    }))
}

/// [`sample_image`] encoded as `format` (PNG, JPEG, WebP or TIFF).
pub fn sample_image_bytes(w: u32, h: u32, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let img = sample_image(w, h);
    // The WebP encoder only takes RGB(A)8, which this is.
    img.write_to(&mut out, format)
        .expect("encoding an in-memory image cannot fail");
    out.into_inner()
}

/// A generated nameplate photo with what is printed on it.
#[derive(Debug, Clone)]
pub struct NameplateFixture {
    /// File name (`bosch-nameplate.jpg`, …).
    pub name: &'static str,
    pub brand: &'static str,
    pub model: &'static str,
    pub serial: &'static str,
    /// `YYYY-MM` when the plate shows a production date.
    pub production_date: Option<&'static str>,
    /// The photo (JPEG).
    pub jpeg: Vec<u8>,
}

/// How a nameplate fixture is printed: page size (points), lines as
/// (x, y from the bottom, size, bold, text), and what happens to the
/// rendered image.
struct PlateSpec {
    name: &'static str,
    brand: &'static str,
    model: &'static str,
    serial: &'static str,
    production_date: Option<&'static str>,
    size: (f32, f32),
    lines: &'static [(f32, f32, f32, bool, &'static str)],
    rotate90: bool,
    noise: bool,
}

const PLATES: &[PlateSpec] = &[
    // BSH layout: brand top left, E-Nr. and FD on one line.
    PlateSpec {
        name: "bosch-nameplate.jpg",
        brand: "Bosch",
        model: "SMV4HCX48E/01",
        serial: "450123987",
        production_date: Some("2019-12"),
        size: (360.0, 200.0),
        lines: &[
            (20.0, 165.0, 22.0, true, "BOSCH"),
            (20.0, 130.0, 12.0, false, "E-Nr. SMV4HCX48E/01     FD 9912"),
            (20.0, 108.0, 12.0, false, "Typ S9KT1B"),
            (20.0, 86.0, 12.0, false, "S/N 450123987"),
            (20.0, 56.0, 10.0, false, "220-240 V ~ 50 Hz   2400 W"),
            (20.0, 36.0, 10.0, false, "Made in Germany"),
        ],
        rotate90: false,
        noise: false,
    },
    // Two columns: labels on the left, values further right.
    PlateSpec {
        name: "miele-nameplate.jpg",
        brand: "Miele",
        model: "WWD320",
        serial: "107654321",
        production_date: Some("2021-05"),
        size: (340.0, 210.0),
        lines: &[
            (230.0, 175.0, 22.0, true, "Miele"),
            (20.0, 140.0, 12.0, false, "Typ"),
            (110.0, 140.0, 12.0, true, "WWD320"),
            (20.0, 116.0, 12.0, false, "Serial No."),
            (110.0, 116.0, 12.0, true, "107654321"),
            (20.0, 92.0, 12.0, false, "Mfg date"),
            (110.0, 92.0, 12.0, false, "05/2021"),
            (20.0, 50.0, 10.0, false, "230 V  50 Hz  10 A"),
        ],
        rotate90: false,
        noise: false,
    },
    // Labels above their values.
    PlateSpec {
        name: "samsung-nameplate.jpg",
        brand: "Samsung",
        model: "WW90T534DAW",
        serial: "R2BK7MX12345",
        production_date: None,
        size: (300.0, 230.0),
        lines: &[
            (20.0, 195.0, 22.0, true, "SAMSUNG"),
            (20.0, 165.0, 9.0, false, "MODEL"),
            (20.0, 147.0, 14.0, true, "WW90T534DAW"),
            (20.0, 120.0, 9.0, false, "SERIAL NO."),
            (20.0, 102.0, 14.0, true, "R2BK7MX12345"),
            (20.0, 60.0, 9.0, false, "220-240 V  50 Hz  2000 W  IPX4"),
        ],
        rotate90: false,
        noise: false,
    },
    // Photographed sideways.
    PlateSpec {
        name: "siemens-nameplate.jpg",
        brand: "Siemens",
        model: "WM14N2G1/24",
        serial: "987654321",
        production_date: Some("2021-05"),
        size: (360.0, 180.0),
        lines: &[
            (20.0, 145.0, 22.0, true, "SIEMENS"),
            (20.0, 110.0, 12.0, false, "E-Nr. WM14N2G1/24     FD 0105"),
            (20.0, 88.0, 12.0, false, "S/N 987654321"),
            (20.0, 52.0, 10.0, false, "230 V  50 Hz  2300 W"),
        ],
        rotate90: true,
        noise: false,
    },
    // A noisy photo.
    PlateSpec {
        name: "aeg-nameplate.jpg",
        brand: "AEG",
        model: "L7FE86FS",
        serial: "01234567",
        production_date: None,
        size: (360.0, 190.0),
        lines: &[
            (20.0, 155.0, 24.0, true, "AEG"),
            (
                20.0,
                118.0,
                12.0,
                false,
                "Mod. L7FE86FS     PNC 914 913 482",
            ),
            (20.0, 94.0, 12.0, false, "Ser.No. 01234567"),
            (20.0, 56.0, 10.0, false, "220-240V  50Hz  2200W"),
        ],
        rotate90: false,
        noise: true,
    },
];

/// Adds deterministic grain and salt-and-pepper specks.
fn add_noise(img: &mut image::GrayImage) {
    let mut state: u32 = 0x2545_f491;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    for p in img.pixels_mut() {
        let r = next();
        let v = i32::from(p.0[0]);
        let v = match r % 100 {
            0 => 0,
            1 => 255,
            _ => v + (i32::try_from(r >> 24).unwrap_or(0) % 81) - 40,
        };
        p.0[0] = v.clamp(0, 255) as u8;
    }
}

/// Five generated nameplate photos (BSH style, two-column, labels above
/// values, one photographed sideways, one noisy), rendered at 200 dpi.
/// Needs PDFium (to rasterise the text).
pub fn nameplates() -> Result<Vec<NameplateFixture>, IngestError> {
    let engine = crate::pdf::engine()?;
    let mut out = Vec::new();
    for spec in PLATES {
        let mut page = Page {
            width: spec.size.0,
            height: spec.size.1,
            rotate: 0,
            crop: None,
            items: Vec::new(),
        };
        for &(x, y, size, bold, text) in spec.lines {
            page = if bold {
                page.heading(x, y, size, text)
            } else {
                page.text(x, y, size, text)
            };
        }
        let pdf = Document {
            pages: vec![page],
            ..Default::default()
        }
        .to_bytes();
        let mut gray = {
            let doc = engine.open_bytes(pdf)?;
            doc.render_gray(0, 200.0)?
        };
        if spec.rotate90 {
            gray = image::imageops::rotate90(&gray);
        }
        if spec.noise {
            add_noise(&mut gray);
        }
        let mut jpeg = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(gray)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .map_err(|e| IngestError::Image(e.to_string()))?;
        out.push(NameplateFixture {
            name: spec.name,
            brand: spec.brand,
            model: spec.model,
            serial: spec.serial,
            production_date: spec.production_date,
            jpeg: jpeg.into_inner(),
        });
    }
    Ok(out)
}

/// Brand and model printed on [`manual_cover`].
pub const COVER_BRAND: &str = "Bosch";
/// See [`COVER_BRAND`].
pub const COVER_MODEL: &str = "SMV4HCX48E";

/// A generated photo (JPEG, 150 dpi) of a paper manual's cover: brand,
/// device type, model and "Instruction manual" (smart drawer purge). Needs PDFium (to rasterise the text).
pub fn manual_cover() -> Result<Vec<u8>, IngestError> {
    let engine = crate::pdf::engine()?;
    let page = Page {
        width: 300.0,
        height: 420.0,
        rotate: 0,
        crop: None,
        items: Vec::new(),
    }
    .heading(30.0, 360.0, 30.0, "BOSCH")
    .text(30.0, 300.0, 16.0, "Dishwasher")
    .heading(30.0, 270.0, 18.0, COVER_MODEL)
    .text(30.0, 120.0, 14.0, "Instruction manual")
    .text(30.0, 96.0, 12.0, "en");
    let pdf = Document {
        pages: vec![page],
        ..Default::default()
    }
    .to_bytes();
    let gray = {
        let doc = engine.open_bytes(pdf)?;
        doc.render_gray(0, 150.0)?
    };
    let mut jpeg = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(gray)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .map_err(|e| IngestError::Image(e.to_string()))?;
    Ok(jpeg.into_inner())
}

/// A small pictogram (an "icon") of `side` pixels: a dark six-armed star
/// on white, like a snowflake symbol.
pub fn icon_image(side: u32) -> Image {
    let c = f64::from(side) / 2.0;
    let mut data = Vec::with_capacity((side * side * 3) as usize);
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = (f64::from(x) + 0.5 - c, f64::from(y) + 0.5 - c);
            let r = (dx * dx + dy * dy).sqrt();
            let a = dy.atan2(dx).rem_euclid(std::f64::consts::PI / 3.0);
            let arm = !(0.18..=std::f64::consts::PI / 3.0 - 0.18).contains(&a) && r < c * 0.9;
            let v = if arm || r < c * 0.2 { 30 } else { 255 };
            data.extend_from_slice(&[v, v, if arm { 160 } else { v }]);
        }
    }
    Image {
        width: side,
        height: side,
        color: ColorSpace::Rgb,
        filter: ImageFilter::Flate,
        data,
    }
}

/// A diagram-like picture of `w`×`h` pixels (frame, diagonal, block).
pub fn diagram_image(w: u32, h: u32) -> Image {
    let img = sample_image(w, h).to_rgb8();
    Image {
        width: w,
        height: h,
        color: ColorSpace::Rgb,
        filter: ImageFilter::Flate,
        data: img.into_raw(),
    }
}

/// Where the pictures of [`figures_document`] are, in points from the
/// bottom-left: `(page index, x, y, w, h)`. Page 2 holds the three legend
/// icons (each followed by its meaning on the same line), page 3 the
/// diagram.
pub const FIGURE_ICONS: &[(usize, f32, f32, f32, f32)] = &[
    (1, 72.0, 600.0, 24.0, 24.0),
    (1, 72.0, 540.0, 24.0, 24.0),
    (1, 72.0, 480.0, 24.0, 24.0),
];
/// See [`FIGURE_ICONS`].
pub const FIGURE_DIAGRAM: (usize, f32, f32, f32, f32) = (2, 100.0, 300.0, 380.0, 260.0);
/// The meanings printed next to the icons of [`figures_document`].
pub const FIGURE_LEGEND: &[&str] = &["Super freeze", "Eco mode", "Door alarm"];

/// A three-page A4 manual (born-digital): page 1 text only, page 2 a
/// control-panel symbol legend (icons with their meaning), page 3 an
/// exploded view (one large picture) with a caption. See
/// [`FIGURE_ICONS`] and [`FIGURE_DIAGRAM`].
pub fn figures_document() -> Document {
    let text = Page::a4()
        .heading(72.0, 760.0, 20.0, "Fridge-freezer FR-200")
        .text(
            72.0,
            720.0,
            12.0,
            "Read this manual before you use the appliance.",
        )
        .text(
            72.0,
            700.0,
            12.0,
            "Keep the door closed as much as possible.",
        )
        .text(72.0, 680.0, 12.0, "Clean the shelves with lukewarm water.");
    let mut legend = Page::a4()
        .heading(72.0, 760.0, 20.0, "Control panel symbols")
        .text(72.0, 720.0, 12.0, "The display shows these symbols:");
    for (&(_, x, y, w, h), meaning) in FIGURE_ICONS.iter().zip(FIGURE_LEGEND) {
        legend.items.push(Item::Image {
            x,
            y,
            w,
            h,
            image: icon_image(48),
        });
        legend = legend.text(x + w + 12.0, y + 7.0, 12.0, meaning);
    }
    let (_, x, y, w, h) = FIGURE_DIAGRAM;
    let mut diagram = Page::a4()
        .heading(72.0, 760.0, 20.0, "Removing the filter")
        .text(
            72.0,
            270.0,
            12.0,
            "Fig. 3: turn the filter anticlockwise to remove it.",
        );
    diagram.items.push(Item::Image {
        x,
        y,
        w,
        h,
        image: diagram_image(380, 260),
    });
    Document {
        pages: vec![text, legend, diagram],
        ..Default::default()
    }
}

/// [`figures_document`] as PDF bytes.
pub fn figures_pdf() -> Vec<u8> {
    figures_document().to_bytes()
}

/// The labels written on [`fuse_box_photo`].
pub const FUSE_LABELS: &[&str] = &["Küche", "Bad", "Waschmaschine", "Licht"];

/// A generated photo (JPEG, 150 dpi) of a fuse box: a row of breakers
/// (dark blocks) with a handwritten-style label under each, see
/// [`FUSE_LABELS`]. `exif` splices in EXIF (with a GPS position) and XMP
/// segments, as a phone camera writes them. Needs PDFium (to rasterise
/// the text).
pub fn fuse_box_photo(exif: bool) -> Result<Vec<u8>, IngestError> {
    let engine = crate::pdf::engine()?;
    let mut page = Page {
        width: 640.0,
        height: 320.0,
        rotate: 0,
        crop: None,
        items: Vec::new(),
    }
    .heading(30.0, 280.0, 18.0, "Sicherungskasten");
    let mut rects = Vec::new();
    for (i, label) in FUSE_LABELS.iter().enumerate() {
        let x = 30.0 + i as f32 * 150.0;
        rects.push([x, 140.0, 40.0, 100.0]);
        page = page.heading(x, 100.0, 16.0, label);
    }
    page.items.push(Item::Rects(rects));
    let pdf = Document {
        pages: vec![page],
        ..Default::default()
    }
    .to_bytes();
    let gray = {
        let doc = engine.open_bytes(pdf)?;
        doc.render_gray(0, 150.0)?
    };
    let mut jpeg = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(gray)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .map_err(|e| IngestError::Image(e.to_string()))?;
    let plain = jpeg.into_inner();
    if !exif {
        return Ok(plain);
    }
    let seg = |marker: u8, body: &[u8]| -> Vec<u8> {
        let len = u16::try_from(body.len() + 2).unwrap_or(u16::MAX);
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&len.to_be_bytes());
        s.extend_from_slice(body);
        s
    };
    let mut out = plain[..2].to_vec();
    out.extend(seg(
        0xE1,
        b"Exif\0\0MM\0\x2a\0\0\0\x08GPSLatitude 52.5200 PhoneCam-9",
    ));
    out.extend(seg(
        0xE1,
        b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>owner=Jane Doe</x:xmpmeta>",
    ));
    out.extend_from_slice(&plain[2..]);
    Ok(out)
}

// ------------------------------------------------- slim edition --

/// What a page of [`slim_manual_pdf`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlimPage {
    /// Running text in a language (ISO 639-1).
    Text(&'static str),
    /// A generic safety page (safety heading, warnings) in a language.
    Safety(&'static str),
    /// A drawing with a few labels and no running text (cover, figures).
    Diagram,
}

/// Pages of [`slim_manual_pdf`].
pub const SLIM_PAGES: usize = 300;

/// The language sections of [`slim_manual_pdf`]: language, first and last
/// page (1-based). Each section opens with three safety pages and has two
/// diagram pages inside it (its 17th and 37th page).
pub const SLIM_SECTIONS: &[(&str, usize, usize)] = &[
    ("en", 4, 62),
    ("de", 64, 122),
    ("fr", 124, 182),
    ("es", 184, 242),
    ("it", 244, 298),
];

/// The layout of [`slim_manual_pdf`], page 1 first: a cover and two
/// figure pages, the [`SLIM_SECTIONS`] with a diagram page between each
/// two (63, 123, 183, 243), and two figure pages at the back (299, 300).
pub fn slim_layout() -> Vec<SlimPage> {
    (1..=SLIM_PAGES)
        .map(|n| {
            match SLIM_SECTIONS
                .iter()
                .find(|(_, first, last)| (*first..=*last).contains(&n))
            {
                Some(&(lang, first, _)) if n < first + 3 => SlimPage::Safety(lang),
                Some(&(_, first, _)) if n == first + 16 || n == first + 36 => SlimPage::Diagram,
                Some(&(lang, _, _)) => SlimPage::Text(lang),
                None => SlimPage::Diagram,
            }
        })
        .collect()
}

/// Sentences of the running text, per language.
fn slim_sentences(lang: &str) -> &'static [&'static str] {
    match lang {
        "de" => &[
            "Öffnen Sie die Tür und legen Sie die Wäsche locker in die Trommel.",
            "Wählen Sie mit dem Drehknopf das passende Programm für die Wäsche aus.",
            "Das Waschmittel gehört in die linke Kammer der Schublade.",
            "Reinigen Sie das Flusensieb regelmäßig, damit das Wasser gut abläuft.",
            "Nach dem Ende des Programms bleibt die Tür noch kurz verriegelt.",
            "Lassen Sie die Tür nach dem Waschen offen, damit die Trommel trocknet.",
            "Bei hartem Wasser empfehlen wir etwas mehr Waschmittel zu verwenden.",
            "Die Anzeige zeigt die restliche Zeit des laufenden Programms an.",
        ],
        "fr" => &[
            "Ouvrez la porte et placez le linge sans le tasser dans le tambour.",
            "Choisissez avec le bouton le programme qui convient à votre linge.",
            "La lessive se met dans le compartiment de gauche du tiroir.",
            "Nettoyez le filtre de vidange de temps en temps pour que l'eau s'écoule bien.",
            "À la fin du programme, la porte reste verrouillée pendant un court moment.",
            "Laissez la porte ouverte après le lavage afin que le tambour sèche.",
            "Si votre eau est calcaire, utilisez un peu plus de lessive que d'habitude.",
            "L'écran affiche le temps qui reste avant la fin du programme en cours.",
        ],
        "es" => &[
            "Abra la puerta y coloque la ropa suelta dentro del tambor.",
            "Elija con el mando el programa adecuado para cada tipo de ropa.",
            "El detergente se pone en el compartimento izquierdo del cajón.",
            "Limpie el filtro de desagüe con frecuencia para que el agua salga bien.",
            "Cuando termina el programa, la puerta sigue bloqueada durante un momento.",
            "Deje la puerta abierta después del lavado para que el tambor se seque.",
            "Si el agua de su casa es dura, utilice un poco más de detergente.",
            "La pantalla muestra el tiempo que falta para terminar el programa.",
        ],
        "it" => &[
            "Aprite lo sportello e mettete il bucato nel cestello senza schiacciarlo.",
            "Scegliete con la manopola il programma adatto ai vostri capi.",
            "Il detersivo va messo nella vaschetta di sinistra del cassetto.",
            "Pulite spesso il filtro di scarico perché l'acqua possa uscire bene.",
            "Alla fine del programma lo sportello resta bloccato ancora per qualche momento.",
            "Lasciate lo sportello aperto dopo il lavaggio, così il cestello si asciuga.",
            "Se l'acqua di casa è molto dura, usate un poco più di detersivo.",
            "Il display mostra quanto tempo manca alla fine del programma in corso.",
        ],
        _ => &[
            "Open the door and put the laundry loosely into the drum.",
            "Turn the selector to choose the right programme for your clothes.",
            "The detergent goes into the left compartment of the drawer.",
            "Clean the drain filter regularly so that the water can run off.",
            "When the programme has finished, the door stays locked for a short while.",
            "Leave the door open after washing so that the drum can dry.",
            "If your water is very hard, we recommend using a little more detergent.",
            "The display shows the time that is left until the programme ends.",
        ],
    }
}

/// The text of a safety page, per language (a heading that opens a safety
/// section and sentences full of warning words, no numbers).
fn slim_safety(lang: &str) -> (&'static str, &'static [&'static str]) {
    match lang {
        "de" => (
            "Sicherheitshinweise",
            &[
                "Warnung: Gefahr durch Stromschlag, niemals mit nassen Händen berühren.",
                "Vorsicht: Kinder niemals mit dem Gerät spielen lassen, Gefahr der Verletzung.",
                "Gefahr: Brandgefahr, das Gerät niemals abdecken und das Risiko beachten.",
                "Warnung: Verletzungen sind möglich, Kinder vom Gerät fernhalten.",
            ],
        ),
        "fr" => (
            "Consignes de sécurité",
            &[
                "Avertissement : risque de choc électrique, ne jamais toucher avec les mains mouillées.",
                "Attention : ne jamais laisser les enfants jouer, risque de blessure.",
                "Avertissement : risque d'incendie, ne jamais couvrir l'appareil.",
                "Attention : blessures possibles, tenir les enfants à distance, risque.",
            ],
        ),
        "es" => (
            "Instrucciones de seguridad",
            &[
                "Advertencia: peligro de descarga eléctrica, nunca tocar con las manos mojadas.",
                "Peligro: los niños nunca deben jugar con el aparato, advertencia.",
                "Advertencia: peligro de incendio, no cubrir nunca el aparato.",
                "Peligro: mantenga a los niños lejos, advertencia de peligro.",
            ],
        ),
        "it" => (
            "Avvertenze di sicurezza",
            &[
                "Attenzione: pericolo di scossa elettrica, non toccare con le mani bagnate.",
                "Pericolo: i bambini non devono giocare con l'apparecchio, attenzione.",
                "Attenzione: pericolo di incendio, non coprire mai l'apparecchio.",
                "Pericolo: tenete lontano i bambini, attenzione al pericolo.",
            ],
        ),
        _ => (
            "Safety instructions",
            &[
                "Warning: risk of electrical shock, never touch the appliance with wet hands.",
                "Danger: never let children play with the appliance, risk of injury.",
                "Caution: fire hazard, never cover the vents and mind the risk of burns.",
                "Warning: injuries are possible, keep children away, danger of suffocation.",
            ],
        ),
    }
}

/// A 300-page multilingual washing-machine manual for the slim edition,
/// laid out per [`slim_layout`]: a cover and figure pages without
/// running text, sections in English, German, French, Spanish and Italian
/// (each opening with three generic safety pages, with two figure pages
/// inside), figure pages between the sections and at the back. Generated
/// at test time (about 300 KB), never stored.
pub fn slim_manual_pdf() -> Vec<u8> {
    let pages = slim_layout()
        .into_iter()
        .enumerate()
        .map(|(i, kind)| {
            let n = i + 1;
            match kind {
                SlimPage::Text(lang) => {
                    let s = slim_sentences(lang);
                    let mut page = Page::a4().heading(72.0, 760.0, 16.0, s[n % s.len()]);
                    for k in 0..5 {
                        page = page.text(72.0, 720.0 - 20.0 * k as f32, 11.0, s[(n + k) % s.len()]);
                    }
                    page.text(290.0, 40.0, 9.0, &n.to_string())
                }
                SlimPage::Safety(lang) => {
                    let (heading, lines) = slim_safety(lang);
                    let mut page = Page::a4().heading(72.0, 760.0, 18.0, heading);
                    for (k, line) in lines.iter().enumerate() {
                        page = page.text(72.0, 720.0 - 20.0 * k as f32, 11.0, line);
                    }
                    page
                }
                SlimPage::Diagram => {
                    let mut page = Page::a4();
                    // A drum, a drawer and a filter flap, drawn as boxes.
                    page.items.push(Item::Rects(vec![
                        [150.0, 400.0, 300.0, 4.0],
                        [150.0, 700.0, 300.0, 4.0],
                        [150.0, 400.0, 4.0, 300.0],
                        [446.0, 400.0, 4.0, 304.0],
                        [180.0, 640.0, 90.0, 30.0],
                        [380.0, 420.0, 50.0, 40.0],
                    ]));
                    page.text(170.0, 680.0, 10.0, "A")
                        .text(390.0, 470.0, 10.0, "B")
                        .text(72.0, 780.0, 14.0, if n == 1 { "WM-3000" } else { "Fig." })
                }
            }
        })
        .collect();
    Document {
        pages,
        info: vec![("Title".into(), "WM-3000 Manual".into())],
        ..Default::default()
    }
    .to_bytes()
}

/// Writes an image-heavy "scanned" manual (memory checks): `pages`
/// A4 pages in English, each with a short paragraph (so it is not sent to
/// OCR and reads as English) and a `side`×`side` RGB picture of random
/// noise that does not compress (about `3 × side²` bytes per page in the
/// file, like a high-resolution scan). Written page by page, so a large
/// fixture never sits in memory; deterministic for a given `seed`.
pub fn write_heavy_manual<W: std::io::Write>(
    out: W,
    pages: usize,
    side: u32,
    seed: u64,
) -> std::io::Result<W> {
    let mut state = seed | 1;
    let mut w = crate::pdfwrite::PdfWriter::new(out)?;
    let lines = slim_sentences("en");
    for n in 1..=pages {
        let mut data = vec![0u8; (side as usize) * (side as usize) * 3];
        for chunk in data.chunks_mut(8) {
            // xorshift64*: fast, incompressible enough for zlib.
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let v = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
        let mut page = Page::a4().heading(72.0, 780.0, 14.0, &format!("Scanned page {n}"));
        for k in 0..3 {
            page = page.text(
                72.0,
                760.0 - 14.0 * k as f32,
                10.0,
                lines[(n + k) % lines.len()],
            );
        }
        page.items.push(Item::Image {
            x: 72.0,
            y: 72.0,
            w: 451.0,
            h: 600.0,
            image: Image {
                width: side,
                height: side,
                color: ColorSpace::Rgb,
                filter: ImageFilter::Flate,
                data,
            },
        });
        w.add_page(&page)?;
    }
    w.finish(&[], &[("Title".into(), "Scanned manual".into())])
}

/// [`write_heavy_manual`] into memory (small sizes, for tests).
pub fn heavy_manual_pdf(pages: usize, side: u32, seed: u64) -> Vec<u8> {
    write_heavy_manual(Vec::new(), pages, side, seed).unwrap_or_default()
}

/// Writes an image-heavy manual whose pages share their pictures (for
/// memory checks): `images` RGB pictures of random noise, `side`×`side`
/// each (about `3 × side²` bytes, stored uncompressed), and `pages` A4
/// pages whose `/Resources` all name every picture (as some scanners and
/// layout programs write them); page `n` draws picture `n mod images`
/// under a short English paragraph headed "`label` page n" (`label`
/// in plain ASCII letters). A page import
/// copies every picture its resources name, so this is the worst case for
/// copying shared resources once per import. Written as it goes, so a large
/// fixture never sits in memory; deterministic for a given `seed`.
pub fn write_shared_image_manual<W: std::io::Write>(
    out: W,
    label: &str,
    pages: usize,
    images: usize,
    side: u32,
    seed: u64,
) -> std::io::Result<W> {
    struct Counting<W> {
        inner: W,
        at: usize,
        offsets: Vec<usize>,
    }
    impl<W: std::io::Write> Counting<W> {
        fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            self.inner.write_all(bytes)?;
            self.at += bytes.len();
            Ok(())
        }
        fn object(&mut self, body: &[u8]) -> std::io::Result<()> {
            self.offsets.push(self.at);
            let head = format!("{} 0 obj\n", self.offsets.len());
            self.put(head.as_bytes())?;
            self.put(body)?;
            self.put(b"\nendobj\n")
        }
    }
    let images = images.max(1);
    let pages = pages.max(1);
    let mut w = Counting {
        inner: out,
        at: 0,
        offsets: Vec::new(),
    };
    w.put(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")?;
    // Objects: 1 catalog, 2 page tree, 3 font, then the pictures, then a
    // page and its content stream per page.
    let first_image = 4;
    let first_page = first_image + images;
    w.object(b"<< /Type /Catalog /Pages 2 0 R >>")?;
    let kids: Vec<String> = (0..pages)
        .map(|i| format!("{} 0 R", first_page + 2 * i))
        .collect();
    w.object(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        )
        .as_bytes(),
    )?;
    w.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")?;
    let mut state = seed | 1;
    let len = (side as usize) * (side as usize) * 3;
    for _ in 0..images {
        w.offsets.push(w.at);
        let head = format!(
            "{} 0 obj\n<< /Type /XObject /Subtype /Image /Width {side} /Height {side} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {len} >>\nstream\n",
            w.offsets.len()
        );
        w.put(head.as_bytes())?;
        let mut row = vec![0u8; side as usize * 3];
        for _ in 0..side {
            for chunk in row.chunks_mut(8) {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                let v = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
            w.put(&row)?;
        }
        w.put(b"\nendstream\nendobj\n")?;
    }
    let names: Vec<String> = (0..images)
        .map(|i| format!("/Im{i} {} 0 R", first_image + i))
        .collect();
    let lines = slim_sentences("en");
    for n in 1..=pages {
        let mut content = format!("BT /F1 14 Tf 72 780 Td ({label} page {n}) Tj ET\n");
        for k in 0..3 {
            let text: String = lines[(n + k) % lines.len()]
                .chars()
                .filter(|c| c.is_ascii() && !matches!(c, '(' | ')' | '\\'))
                .collect();
            content.push_str(&format!(
                "BT /F1 10 Tf 72 {} Td ({text}) Tj ET\n",
                760 - 14 * k
            ));
        }
        content.push_str(&format!(
            "q 451 0 0 600 72 72 cm /Im{} Do Q\n",
            (n - 1) % images
        ));
        let page_obj = first_page + 2 * (n - 1);
        w.object(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R \
                 /Resources << /Font << /F1 3 0 R >> /XObject << {} >> >> >>",
                page_obj + 1,
                names.join(" ")
            )
            .as_bytes(),
        )?;
        w.object(
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .as_bytes(),
        )?;
    }
    let xref = w.at;
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", w.offsets.len() + 1);
    for o in &w.offsets {
        table.push_str(&format!("{o:010} 00000 n \n"));
    }
    table.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        w.offsets.len() + 1
    ));
    w.put(table.as_bytes())?;
    Ok(w.inner)
}

/// [`write_shared_image_manual`] into memory (small sizes, for tests).
pub fn shared_image_pdf(label: &str, pages: usize, images: usize, side: u32, seed: u64) -> Vec<u8> {
    write_shared_image_manual(Vec::new(), label, pages, images, side, seed).unwrap_or_default()
}

/// One manual of the large-import measure ([`large_corpus`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeManual {
    /// File name (`NN-brand-device.pdf`).
    pub file: String,
    pub brand: &'static str,
    pub device: &'static str,
    /// Printed on the cover only.
    pub model: String,
    pub pages: usize,
    /// Pages 3, 4, … rasterised at 300 dpi without a text layer (OCR).
    pub scanned: usize,
    /// Side of the incompressible picture on every other page (0: none).
    pub picture_side: u32,
    pub seed: u64,
}

/// An error code printed in a [`LargeManual`]'s code tables: the code,
/// the 1-based page it is explained on and whether that page is scanned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeCode {
    pub code: String,
    pub page: usize,
    pub scanned: bool,
}

const LARGE_BRANDS: [(&str, &str, &str); 20] = [
    ("Bosch", "dishwasher", "SMV"),
    ("Miele", "washing machine", "WWD"),
    ("Siemens", "oven", "HB"),
    ("AEG", "tumble dryer", "T8D"),
    ("Liebherr", "fridge", "CNd"),
    ("Samsung", "microwave", "MS"),
    ("LG", "television", "OLED"),
    ("Whirlpool", "hob", "WL"),
    ("Electrolux", "cooker hood", "LFV"),
    ("Beko", "freezer", "RFNE"),
    ("Gorenje", "boiler", "TGR"),
    ("Haier", "air conditioner", "AS"),
    ("Smeg", "coffee machine", "BCC"),
    ("Neff", "steam oven", "C17"),
    ("Candy", "washer dryer", "CSW"),
    ("Grundig", "sound bar", "GSB"),
    ("Panasonic", "bread maker", "SD"),
    ("Philips", "air fryer", "HD"),
    ("DeLonghi", "dehumidifier", "DEX"),
    ("Dyson", "vacuum cleaner", "V"),
];

/// The 20 manuals of the large-import measure: 3,000 pages in
/// all, 60 of them scanned (OCR) in four manuals, two manuals with an
/// incompressible picture on every other page (about 25 MiB each), the
/// rest born-digital text in English, German and French with diagrams
/// and error-code tables. Generated at run time, never stored.
pub fn large_corpus() -> Vec<LargeManual> {
    const PAGES: [usize; 20] = [
        300, 250, 220, 200, 180, 170, 160, 150, 150, 140, 130, 120, 120, 110, 100, 100, 90, 80, 70,
        160,
    ];
    LARGE_BRANDS
        .iter()
        .zip(PAGES)
        .enumerate()
        .map(|(i, (&(brand, device, prefix), pages))| LargeManual {
            file: format!(
                "{:02}-{}-{}.pdf",
                i + 1,
                brand.to_lowercase(),
                device.replace(' ', "-")
            ),
            brand,
            device,
            model: format!("{prefix}{}", 4000 + 37 * i),
            pages,
            scanned: if i % 5 == 0 { 15 } else { 0 },
            picture_side: if i == 7 || i == 13 { 400 } else { 0 },
            seed: i as u64 + 1,
        })
        .collect()
}

impl LargeManual {
    fn index(&self) -> usize {
        LARGE_BRANDS
            .iter()
            .position(|b| b.0 == self.brand)
            .unwrap_or(0)
    }

    /// Pages (1-based) with an error-code table: every 25th from page 5
    /// (page 5 is scanned when the manual has scans).
    fn table_pages(&self) -> impl Iterator<Item = usize> + '_ {
        (5..=self.pages).step_by(25)
    }

    /// The error codes of the manual's tables (unique in the corpus).
    pub fn codes(&self) -> Vec<LargeCode> {
        let i = self.index();
        self.table_pages()
            .enumerate()
            .flat_map(|(t, page)| {
                (0..4).map(move |j| LargeCode {
                    code: format!("{}{}{:02}", ["E", "F", "H"][(t + j) % 3], i + 1, t * 4 + j),
                    page,
                    scanned: false,
                })
            })
            .map(|mut c| {
                c.scanned = (3..3 + self.scanned).contains(&c.page);
                c
            })
            .collect()
    }

    fn lang(&self, page: usize) -> &'static str {
        // English first, then German, then French.
        let at = page * 10 / self.pages.max(1);
        match at {
            0..=3 => "en",
            4..=6 => "de",
            _ => "fr",
        }
    }

    /// Page `n` (1-based) as printed (before any rasterising).
    fn page(&self, n: usize, codes: &[LargeCode]) -> Page {
        let lang = self.lang(n);
        let s = slim_sentences(lang);
        if n == 1 {
            return Page::a4()
                .heading(72.0, 700.0, 28.0, self.brand)
                .heading(
                    72.0,
                    660.0,
                    18.0,
                    &format!("{} {}", self.device, self.model),
                )
                .text(72.0, 620.0, 14.0, "Instructions for use")
                .text(72.0, 600.0, 12.0, s[n % s.len()]);
        }
        let section = n * 12 / self.pages.max(1) + 1;
        let mut page = Page::a4().heading(
            72.0,
            770.0,
            15.0,
            &format!("{section}.{} {}", n % 9 + 1, s[(n + section) % s.len()]),
        );
        let table: Vec<&LargeCode> = codes.iter().filter(|c| c.page == n).collect();
        if !table.is_empty() {
            let mut y = 730.0;
            page = page.heading(
                72.0,
                y,
                12.0,
                if lang == "en" {
                    "Error codes"
                } else {
                    "Fehlercodes / Codes d'erreur"
                },
            );
            for c in table {
                y -= 22.0;
                page = page.text(72.0, y, 12.0, &c.code).text(
                    140.0,
                    y,
                    11.0,
                    s[(n + c.code.len()) % s.len()],
                );
            }
        }
        let lines = if n.is_multiple_of(10) { 6 } else { 14 };
        for k in 0..lines {
            page = page.text(
                72.0,
                560.0 - 18.0 * k as f32,
                11.0,
                s[(n * 3 + k + self.index()) % s.len()],
            );
        }
        if n.is_multiple_of(10) {
            page.items.push(Item::Rects(vec![
                [150.0, 120.0, 300.0, 4.0],
                [150.0, 300.0, 300.0, 4.0],
                [150.0, 120.0, 4.0, 180.0],
                [446.0, 120.0, 4.0, 184.0],
            ]));
        }
        page.text(290.0, 40.0, 9.0, &n.to_string())
    }
}

/// Writes manual `m` of [`large_corpus`] page by page (never held in
/// memory); deterministic. Scanned pages need PDFium.
pub fn write_large_manual<W: std::io::Write>(out: W, m: &LargeManual) -> Result<W, IngestError> {
    let codes = m.codes();
    let mut state = m.seed | 1;
    let mut w = crate::pdfwrite::PdfWriter::new(out)?;
    let mut bookmarks = Vec::new();
    let mut section = 0;
    for n in 1..=m.pages {
        let printed = m.page(n, &codes);
        let mut page = if (3..3 + m.scanned).contains(&n) {
            let one = Document {
                pages: vec![printed],
                ..Document::default()
            };
            scan_page(&one.to_bytes(), 0, 300.0)?
        } else {
            printed
        };
        if m.picture_side > 0 && n.is_multiple_of(2) {
            let side = m.picture_side;
            let mut data = vec![0u8; (side as usize) * (side as usize) * 3];
            for chunk in data.chunks_mut(8) {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                let v = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
            page.items.push(Item::Image {
                x: 320.0,
                y: 600.0,
                w: 200.0,
                h: 150.0,
                image: Image {
                    width: side,
                    height: side,
                    color: ColorSpace::Rgb,
                    filter: ImageFilter::Flate,
                    data,
                },
            });
        }
        let s = n * 12 / m.pages.max(1) + 1;
        if s != section {
            section = s;
            bookmarks.push(Bookmark {
                level: 0,
                title: format!("Chapter {s}"),
                page: n - 1,
            });
        }
        w.add_page(&page)?;
    }
    Ok(w.finish(
        &bookmarks,
        &[(
            "Title".into(),
            format!("{} {} {}", m.brand, m.device, m.model),
        )],
    )?)
}
