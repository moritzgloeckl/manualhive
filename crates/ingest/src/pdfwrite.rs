//! A minimal PDF writer: pages with text (standard Helvetica fonts,
//! WinAnsi encoding; see [`printable`]), images and filled rectangles, bookmarks (outlines) and
//! document info.
//!
//! Used to wrap uploaded images into a one-page PDF, to print label sheets
//! (QR codes drawn as rectangles) and to generate test fixtures. It writes plain, uncompressed object streams (image data may be
//! DCT/JPEG or Flate compressed) with a classic cross-reference table.

use std::fmt::Write as _;
use std::io::Write as _;

/// How image sample data is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFilter {
    /// JPEG bytes, embedded as-is (`/DCTDecode`).
    Dct,
    /// Raw samples, zlib-compressed here (`/FlateDecode`).
    Flate,
}

/// Colour space of image samples (8 bits per component).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Gray,
    Rgb,
}

impl ColorSpace {
    fn name(self) -> &'static str {
        match self {
            ColorSpace::Gray => "/DeviceGray",
            ColorSpace::Rgb => "/DeviceRGB",
        }
    }
    /// Bytes per pixel of raw samples.
    pub fn components(self) -> usize {
        match self {
            ColorSpace::Gray => 1,
            ColorSpace::Rgb => 3,
        }
    }
}

/// An image to place on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub color: ColorSpace,
    pub filter: ImageFilter,
    /// JPEG bytes for [`ImageFilter::Dct`], raw samples (row-major, top row
    /// first) for [`ImageFilter::Flate`].
    pub data: Vec<u8>,
}

/// Something drawn on a page. Coordinates are PDF points from the bottom-left
/// corner of the page (y up).
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// One line of text starting at baseline `(x, y)`.
    Text {
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        text: String,
    },
    /// An image filling the rectangle with lower-left corner `(x, y)`.
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        image: Image,
    },
    /// Black filled rectangles `[x, y, w, h]` (lower-left corner), painted as
    /// one path, e.g. the dark modules of a QR code.
    Rects(Vec<[f32; 4]>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub width: f32,
    pub height: f32,
    /// `/Rotate` (multiple of 90).
    pub rotate: i32,
    /// `/CropBox [x0 y0 x1 y1]` in points, if any (the visible part of the
    /// page).
    pub crop: Option<[f32; 4]>,
    pub items: Vec<Item>,
}

impl Page {
    /// An empty A4 portrait page.
    pub fn a4() -> Self {
        Page {
            width: 595.0,
            height: 842.0,
            rotate: 0,
            crop: None,
            items: Vec::new(),
        }
    }

    pub fn text(mut self, x: f32, y: f32, size: f32, text: &str) -> Self {
        self.items.push(Item::Text {
            x,
            y,
            size,
            bold: false,
            text: text.to_owned(),
        });
        self
    }

    pub fn heading(mut self, x: f32, y: f32, size: f32, text: &str) -> Self {
        self.items.push(Item::Text {
            x,
            y,
            size,
            bold: true,
            text: text.to_owned(),
        });
        self
    }
}

/// A bookmark: `level` 0 is top level; entries are listed in document order
/// and nest under the closest preceding entry with a smaller level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub level: usize,
    pub title: String,
    /// 0-based page index.
    pub page: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    pub pages: Vec<Page>,
    pub bookmarks: Vec<Bookmark>,
    /// Document information entries, e.g. `("Title", "...")`.
    pub info: Vec<(String, String)>,
}

/// Whether page text can show `c`. Text is set in the PDF base fonts
/// (Helvetica) with WinAnsiEncoding, so no font has to be embedded: that
/// covers Latin-1 plus a few typographic marks (€ … – — „ “ ” ‘ ’ • ™ Œ œ),
/// i.e. most Western and Central European captions, but not Greek, Cyrillic,
/// CJK, emoji and the like. Anything else prints as `?` (the UI warns before
/// printing a sticker caption with such characters; it mirrors this list in
/// `web/src/lib/stickers.ts`).
pub fn printable(c: char) -> bool {
    win_ansi(c).is_some() || fallback(c).is_some()
}

/// ASCII stand-ins for a few common characters WinAnsi lacks.
fn fallback(c: char) -> Option<&'static str> {
    Some(match c {
        '→' | '⇒' | '➔' => "->",
        '←' | '⇐' => "<-",
        '↔' => "<->",
        '≤' => "<=",
        '≥' => ">=",
        '≠' => "!=",
        '−' => "-",
        '\u{2010}' | '\u{2011}' => "-",
        '\u{2009}' | '\u{202F}' | '\u{2007}' => " ",
        _ => return None,
    })
}

/// The distinct characters of `text` that page text cannot show, in order.
pub fn unprintable(text: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for c in text.chars() {
        if !printable(c) && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Maps a character to WinAnsiEncoding (`None` when not representable).
fn win_ansi(c: char) -> Option<u8> {
    let u = c as u32;
    match u {
        0x20..=0x7E | 0xA0..=0xFF => Some(u as u8),
        // The whole 0x80–0x9F range of WinAnsiEncoding (0x81, 0x8D, 0x8F,
        // 0x90 and 0x9D are unassigned).
        _ => Some(match c {
            '€' => 0x80,
            '‚' => 0x82,
            'ƒ' => 0x83,
            '„' => 0x84,
            '…' => 0x85,
            '†' => 0x86,
            '‡' => 0x87,
            'ˆ' => 0x88,
            '‰' => 0x89,
            'Š' => 0x8A,
            '‹' => 0x8B,
            'Œ' => 0x8C,
            'Ž' => 0x8E,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            '˜' => 0x98,
            '™' => 0x99,
            'š' => 0x9A,
            '›' => 0x9B,
            'œ' => 0x9C,
            'ž' => 0x9E,
            'Ÿ' => 0x9F,
            _ => return None,
        }),
    }
}

/// Advance widths (1/1000 em) of Helvetica for ASCII 32..=126.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278,
    278, // space../
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0..9
    278, 278, 584, 584, 584, 556, 1015, // :..@
    667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667,
    611, 722, 667, 944, 667, 667, 611, // A..Z
    278, 278, 278, 469, 556, 333, // [..`
    556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500,
    278, 556, 500, 722, 500, 500, 500, // a..z
    334, 260, 334, 584, // {..~
];

/// Advance widths (1/1000 em) of Helvetica-Bold for ASCII 32..=126.
const HELVETICA_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278,
    278, // space../
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0..9
    333, 333, 584, 584, 584, 611, 975, // :..@
    722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667,
    611, 722, 667, 944, 667, 667, 611, // A..Z
    333, 278, 333, 584, 556, 333, // [..`
    556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556,
    333, 611, 556, 778, 556, 556, 500, // a..z
    389, 280, 389, 584, // {..~
];

/// Width in points of `text` set in Helvetica (bold) at `size`. Characters
/// outside ASCII are estimated generously (wide capitals), so text measured
/// to fit does fit.
pub fn text_width(text: &str, size: f32, bold: bool) -> f32 {
    let table = if bold { &HELVETICA_BOLD } else { &HELVETICA };
    let ascii = |c: char| u32::from(table[(c as usize) - 32]);
    let units: u32 = text
        .chars()
        .map(|c| match c {
            ' '..='~' => ascii(c),
            _ if win_ansi(c).is_none() && fallback(c).is_some() => {
                fallback(c).unwrap_or_default().chars().map(ascii).sum()
            }
            '‹' | '›' => 333,
            '…' | '—' | '‰' | '™' => 1000,
            '·' | '•' => 350,
            _ if c.is_uppercase() => 778,
            _ => 611,
        })
        .sum();
    units as f32 * size / 1000.0
}

/// A PDF literal string in WinAnsi (unrepresentable characters, see
/// [`printable`], become `?`).
fn literal(text: &str) -> Vec<u8> {
    let mut out = vec![b'('];
    let mut push = |b: u8| match b {
        b'(' | b')' | b'\\' => {
            out.push(b'\\');
            out.push(b);
        }
        _ => out.push(b),
    };
    for c in text.chars() {
        match (win_ansi(c), fallback(c)) {
            (Some(b), _) => push(b),
            (None, Some(s)) => s.bytes().for_each(&mut push),
            (None, None) => push(b'?'),
        }
    }
    out.push(b')');
    out
}

/// A PDF text string (bookmark titles, info values) as UTF-16BE hex.
fn text_string(text: &str) -> String {
    let mut s = String::from("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(s, "{unit:04X}");
    }
    s.push('>');
    s
}

/// PDF name for an info key (letters and digits only).
fn name(key: &str) -> String {
    let clean: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("/{clean}")
}

fn num(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" || s == "-0" {
        "0".into()
    } else {
        s.to_owned()
    }
}

/// Counts the bytes written through it (object offsets for the xref).
struct Counting<W> {
    inner: W,
    pos: u64,
}

impl<W: std::io::Write> std::io::Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing into a Vec cannot fail.
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}

/// Writes a PDF page by page into `W` (a file, say): each page's content
/// and images are written and dropped as soon as the page is added, so a
/// long document with many images needs memory for one page only. The page
/// tree, outlines, catalog and cross-reference table follow in
/// [`finish`](Self::finish).
pub struct PdfWriter<W: std::io::Write> {
    out: Counting<W>,
    /// Byte offset of each object (object number = index + 1).
    offsets: Vec<Option<u64>>,
    catalog: usize,
    pages_id: usize,
    font: usize,
    font_bold: usize,
    page_ids: Vec<usize>,
}

impl<W: std::io::Write> PdfWriter<W> {
    /// Starts a PDF (writes the header and the fonts).
    pub fn new(inner: W) -> std::io::Result<Self> {
        let mut w = PdfWriter {
            out: Counting { inner, pos: 0 },
            offsets: Vec::new(),
            catalog: 0,
            pages_id: 0,
            font: 0,
            font_bold: 0,
            page_ids: Vec::new(),
        };
        w.out.write_all(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        w.catalog = w.reserve();
        w.pages_id = w.reserve();
        w.font = w.add(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        )?;
        w.font_bold = w.add(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>",
        )?;
        Ok(w)
    }

    /// Pages added so far.
    pub fn page_count(&self) -> usize {
        self.page_ids.len()
    }

    fn reserve(&mut self) -> usize {
        self.offsets.push(None);
        self.offsets.len()
    }

    fn write_obj(&mut self, id: usize, body: &[u8]) -> std::io::Result<()> {
        self.offsets[id - 1] = Some(self.out.pos);
        self.out.write_all(format!("{id} 0 obj\n").as_bytes())?;
        self.out.write_all(body)?;
        self.out.write_all(b"\nendobj\n")
    }

    fn add(&mut self, body: &[u8]) -> std::io::Result<usize> {
        let id = self.reserve();
        self.write_obj(id, body)?;
        Ok(id)
    }

    fn add_stream(&mut self, dict: &str, data: &[u8]) -> std::io::Result<usize> {
        let id = self.reserve();
        self.offsets[id - 1] = Some(self.out.pos);
        self.out.write_all(
            format!("{id} 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(),
        )?;
        self.out.write_all(data)?;
        self.out.write_all(b"\nendstream\nendobj\n")?;
        Ok(id)
    }

    /// Writes one page (and its images). Returns its 0-based index.
    pub fn add_page(&mut self, page: &Page) -> std::io::Result<usize> {
        let mut content = Vec::new();
        let mut xobjects = String::new();
        for (i, item) in page.items.iter().enumerate() {
            match item {
                Item::Text {
                    x,
                    y,
                    size,
                    bold,
                    text,
                } => {
                    let f = if *bold { "/F2" } else { "/F1" };
                    content.extend_from_slice(
                        format!("BT {f} {} Tf {} {} Td ", num(*size), num(*x), num(*y)).as_bytes(),
                    );
                    content.extend_from_slice(&literal(text));
                    content.extend_from_slice(b" Tj ET\n");
                }
                Item::Rects(rects) => {
                    if rects.is_empty() {
                        continue;
                    }
                    content.extend_from_slice(b"q 0 g\n");
                    for [x, y, rw, rh] in rects {
                        content.extend_from_slice(
                            format!("{} {} {} {} re\n", num(*x), num(*y), num(*rw), num(*rh))
                                .as_bytes(),
                        );
                    }
                    content.extend_from_slice(b"f Q\n");
                }
                Item::Image {
                    x,
                    y,
                    w: iw,
                    h,
                    image,
                } => {
                    let dict = |filter: &str| {
                        format!(
                            "/Type /XObject /Subtype /Image /Width {} /Height {} \
                             /ColorSpace {} /BitsPerComponent 8 /Filter {filter}",
                            image.width,
                            image.height,
                            image.color.name()
                        )
                    };
                    let id = match image.filter {
                        ImageFilter::Dct => self.add_stream(&dict("/DCTDecode"), &image.data)?,
                        ImageFilter::Flate => {
                            self.add_stream(&dict("/FlateDecode"), &deflate(&image.data))?
                        }
                    };
                    let _ = write!(xobjects, " /Im{i} {id} 0 R");
                    content.extend_from_slice(
                        format!(
                            "q {} 0 0 {} {} {} cm /Im{i} Do Q\n",
                            num(*iw),
                            num(*h),
                            num(*x),
                            num(*y)
                        )
                        .as_bytes(),
                    );
                }
            }
        }
        let content_id = self.add_stream("", &content)?;
        let xobj = if xobjects.is_empty() {
            String::new()
        } else {
            format!(" /XObject <<{xobjects} >>")
        };
        let crop = page
            .crop
            .map(|c| {
                format!(
                    " /CropBox [{} {} {} {}]",
                    num(c[0]),
                    num(c[1]),
                    num(c[2]),
                    num(c[3])
                )
            })
            .unwrap_or_default();
        let page_id = self.add(
            format!(
                "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 {} {}]{crop} /Rotate {} \
                 /Resources << /Font << /F1 {} 0 R /F2 {} 0 R >>{xobj} >> \
                 /Contents {content_id} 0 R >>",
                self.pages_id,
                num(page.width),
                num(page.height),
                page.rotate,
                self.font,
                self.font_bold,
            )
            .as_bytes(),
        )?;
        self.page_ids.push(page_id);
        Ok(self.page_ids.len() - 1)
    }

    /// Writes the page tree, the outlines (`bookmarks`), the document
    /// information and the cross-reference table; returns the sink.
    pub fn finish(
        mut self,
        bookmarks: &[Bookmark],
        info: &[(String, String)],
    ) -> std::io::Result<W> {
        let kids: Vec<String> = self.page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        let pages_id = self.pages_id;
        self.write_obj(
            pages_id,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                self.page_ids.len()
            )
            .as_bytes(),
        )?;
        let outlines = self.write_outlines(bookmarks)?;
        let outlines_ref = outlines
            .map(|id| format!(" /Outlines {id} 0 R /PageMode /UseOutlines"))
            .unwrap_or_default();
        let catalog = self.catalog;
        self.write_obj(
            catalog,
            format!("<< /Type /Catalog /Pages {pages_id} 0 R{outlines_ref} >>").as_bytes(),
        )?;
        let info_id = if info.is_empty() {
            None
        } else {
            let entries: Vec<String> = info
                .iter()
                .map(|(k, v)| format!("{} {}", name(k), text_string(v)))
                .collect();
            Some(self.add(format!("<< {} >>", entries.join(" ")).as_bytes())?)
        };
        let xref = self.out.pos;
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1);
        for off in &self.offsets {
            // Every reserved object is written above.
            let _ = writeln!(table, "{:010} 00000 n ", off.unwrap_or(0));
        }
        let info_ref = info_id
            .map(|id| format!(" /Info {id} 0 R"))
            .unwrap_or_default();
        let _ = write!(
            table,
            "trailer\n<< /Size {} /Root {catalog} 0 R{info_ref} >>\nstartxref\n{xref}\n%%EOF\n",
            self.offsets.len() + 1
        );
        self.out.write_all(table.as_bytes())?;
        self.out.flush()?;
        Ok(self.out.inner)
    }

    /// Writes the outline tree; returns the id of the `/Outlines` dictionary.
    fn write_outlines(&mut self, bookmarks: &[Bookmark]) -> std::io::Result<Option<usize>> {
        let page_ids = self.page_ids.clone();
        let marks: Vec<&Bookmark> = bookmarks
            .iter()
            .filter(|b| b.page < page_ids.len())
            .collect();
        if marks.is_empty() {
            return Ok(None);
        }
        let root = self.reserve();
        let ids: Vec<usize> = marks.iter().map(|_| self.reserve()).collect();
        // Parent (index into marks, or None for root) of each entry.
        let mut parents: Vec<Option<usize>> = Vec::with_capacity(marks.len());
        let mut stack: Vec<usize> = Vec::new();
        for (i, b) in marks.iter().enumerate() {
            while stack.last().is_some_and(|&p| marks[p].level >= b.level) {
                stack.pop();
            }
            parents.push(stack.last().copied());
            stack.push(i);
        }
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); marks.len()];
        let mut top: Vec<usize> = Vec::new();
        for (i, p) in parents.iter().enumerate() {
            match p {
                Some(p) => children[*p].push(i),
                None => top.push(i),
            }
        }
        // Count of all descendants (outline items are written open), from
        // the last entry back: children always follow their parent.
        let mut descendants = vec![0usize; marks.len()];
        for i in (0..marks.len()).rev() {
            descendants[i] = children[i].iter().map(|&c| 1 + descendants[c]).sum();
        }
        for (i, b) in marks.iter().enumerate() {
            let siblings = parents[i].map_or(&top, |p| &children[p]);
            let pos = siblings.iter().position(|&s| s == i).unwrap_or(0);
            let parent_id = parents[i].map_or(root, |p| ids[p]);
            let mut d = format!(
                "<< /Title {} /Parent {parent_id} 0 R /Dest [{} 0 R /XYZ null null null]",
                text_string(&b.title),
                page_ids[b.page]
            );
            if pos > 0 {
                let _ = write!(d, " /Prev {} 0 R", ids[siblings[pos - 1]]);
            }
            if let Some(&next) = siblings.get(pos + 1) {
                let _ = write!(d, " /Next {} 0 R", ids[next]);
            }
            if let (Some(&first), Some(&last)) = (children[i].first(), children[i].last()) {
                let _ = write!(
                    d,
                    " /First {} 0 R /Last {} 0 R /Count {}",
                    ids[first], ids[last], descendants[i]
                );
            }
            d.push_str(" >>");
            self.write_obj(ids[i], d.as_bytes())?;
        }
        let total: usize = top.iter().map(|&t| 1 + descendants[t]).sum();
        self.write_obj(
            root,
            format!(
                "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {total} >>",
                ids[top[0]],
                ids[*top.last().unwrap_or(&top[0])],
            )
            .as_bytes(),
        )?;
        Ok(Some(root))
    }
}

impl Document {
    /// Serializes the document.
    pub fn to_bytes(&self) -> Vec<u8> {
        // Writing into a Vec cannot fail.
        let write = || -> std::io::Result<Vec<u8>> {
            let mut w = PdfWriter::new(Vec::new())?;
            for page in &self.pages {
                w.add_page(page)?;
            }
            w.finish(&self.bookmarks, &self.info)
        };
        write().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_text_and_structure() {
        assert_eq!(literal("a(b)\\ü€Ω"), b"(a\\(b\\)\\\\\xFC\x80?)".to_vec());
        assert!(printable('ß') && printable('·') && printable('€') && printable('…'));
        assert!(!printable('Ω') && !printable('Ж') && !printable('中') && !printable('\n'));
        assert_eq!(
            unprintable("Küche · Плита Ж Ж 洗"),
            vec!['П', 'л', 'и', 'т', 'а', 'Ж', '洗']
        );
        assert!(unprintable("Spülmaschine – Fehlercodes „E15“").is_empty());
        // The location separator and the rest of WinAnsi's 0x80–0x9F.
        assert_eq!(
            literal("Basement › Boiler room"),
            b"(Basement \x9B Boiler room)".to_vec()
        );
        assert_eq!(
            literal("‹šžŠŽŸ‰†‡ƒˆ˜€"),
            b"(\x8B\x9A\x9E\x8A\x8E\x9F\x89\x86\x87\x83\x88\x98\x80)".to_vec()
        );
        assert!(unprintable("‹ › š ž Š Ž Ÿ ‰ † ‡ ƒ ˆ ˜ €").is_empty());
        // Stand-ins for arrows and the like.
        assert_eq!(literal("A → B ≤ C"), b"(A -> B <= C)".to_vec());
        assert_eq!(text_width("→", 10.0, false), text_width("->", 10.0, false));
        assert_eq!(text_string("Aé"), "<FEFF004100E9>");
        assert_eq!(num(12.0), "12");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(-0.0001), "0");
        let doc = Document {
            pages: vec![Page::a4().text(72.0, 700.0, 12.0, "Hello"), Page::a4()],
            bookmarks: vec![
                Bookmark {
                    level: 0,
                    title: "One".into(),
                    page: 0,
                },
                Bookmark {
                    level: 1,
                    title: "One.A".into(),
                    page: 1,
                },
                Bookmark {
                    level: 0,
                    title: "Dropped".into(),
                    page: 7,
                },
            ],
            info: vec![("Title".into(), "Test".into())],
        };
        let bytes = doc.to_bytes();
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.starts_with("%PDF-1.7"));
        assert!(s.contains("/Count 2"));
        assert!(s.contains("(Hello) Tj"));
        assert!(s.ends_with("%%EOF\n"));
        // Every xref offset points at its object.
        let xref = 1 + bytes.windows(6).rposition(|w| w == b"\nxref\n").unwrap();
        let table = String::from_utf8(bytes[xref..].to_vec()).unwrap();
        let mut n = 0;
        for (i, line) in table
            .lines()
            .skip(3)
            .take_while(|l| l.len() == 19)
            .enumerate()
        {
            let off: usize = line[..10].parse().unwrap();
            let want = format!("{} 0 obj", i + 1);
            assert!(
                bytes[off..].starts_with(want.as_bytes()),
                "object {}",
                i + 1
            );
            n += 1;
        }
        assert!(n >= 8);
    }
}
