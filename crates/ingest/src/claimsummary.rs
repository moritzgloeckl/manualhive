//! The summary page of a warranty claim pack: a plain A4 PDF with
//! the device facts, the nameplate photo, what is on file (receipt,
//! warranty card), the fault log and the repair history, ready to send to a
//! seller or manufacturer.
//!
//! The caller decides the wording (sections of label/value facts and text
//! paragraphs); this module only lays it out: text wraps at the margins,
//! long sections continue on the next page. Text uses the PDF base fonts
//! (see [`pdfwrite::printable`](crate::pdfwrite::printable)).

use std::io::Cursor;

use image::ImageReader;

use crate::imagewrap::{limits, raw_image};
use crate::pdfwrite::{Document, Image, Item, Page, text_width};

/// One line of a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A label and its value ("Serial", "FD-9912").
    Fact(String, String),
    /// A paragraph.
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    pub title: String,
    /// Under the title, e.g. "Prepared on 2026-12-09 with Manual Hive".
    pub subtitle: String,
    /// The nameplate (device) photo, shown top right.
    pub photo: Option<Image>,
    pub sections: Vec<Section>,
}

const MARGIN: f32 = 56.0;
const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const BODY: f32 = 10.5;
const LEADING: f32 = 15.0;
const LABEL_W: f32 = 130.0;
const PHOTO_MAX: f32 = 130.0;

/// Decodes a stored photo (JPEG, PNG, WebP) for [`Summary::photo`];
/// `None` when it cannot be read.
pub fn photo(bytes: &[u8]) -> Option<Image> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    let img = reader.decode().ok()?;
    // A summary needs no more than a thumbnail.
    let img = img.thumbnail(600, 600);
    Some(raw_image(&img))
}

/// Splits `text` into lines no wider than `width` points (words longer
/// than a line are cut).
pub fn wrap(text: &str, size: f32, bold: bool, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if text_width(&candidate, size, bold) <= width {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // The word alone: cut it while it is too wide. Each cut scans
            // only as far as one line holds, so a long word costs linear
            // time.
            let mut rest = word;
            let mut buf = [0u8; 4];
            loop {
                let mut used = 0.0;
                let mut end = 0;
                for (i, c) in rest.char_indices() {
                    let w = text_width(c.encode_utf8(&mut buf), size, bold);
                    if used + w > width && end > 0 {
                        break;
                    }
                    used += w;
                    end = i + c.len_utf8();
                }
                if end >= rest.len() {
                    break;
                }
                lines.push(rest[..end].to_owned());
                rest = &rest[end..];
            }
            line = rest.to_owned();
        }
        lines.push(line);
    }
    while lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

struct Layout {
    pages: Vec<Page>,
    y: f32,
}

impl Layout {
    fn page(&mut self) -> &mut Page {
        if self.pages.is_empty() {
            self.pages.push(Page::a4());
        }
        self.pages.last_mut().expect("a page")
    }

    /// Makes room for `h` points, starting a new page when needed.
    fn room(&mut self, h: f32) {
        if self.y - h < MARGIN {
            self.pages.push(Page::a4());
            self.y = PAGE_H - MARGIN;
        }
    }

    fn text(&mut self, x: f32, size: f32, bold: bool, text: &str) {
        let y = self.y;
        self.page().items.push(Item::Text {
            x,
            y,
            size,
            bold,
            text: text.to_owned(),
        });
    }
}

/// Renders the summary as a PDF.
pub fn render(s: &Summary) -> Vec<u8> {
    let mut l = Layout {
        pages: vec![Page::a4()],
        y: PAGE_H - MARGIN,
    };
    let full = PAGE_W - 2.0 * MARGIN;
    let mut head_width = full;
    if let Some(img) = &s.photo {
        let scale = PHOTO_MAX / img.width.max(img.height).max(1) as f32;
        let (w, h) = (img.width as f32 * scale, img.height as f32 * scale);
        l.page().items.push(Item::Image {
            x: PAGE_W - MARGIN - w,
            y: PAGE_H - MARGIN - h,
            w,
            h,
            image: img.clone(),
        });
        head_width = full - PHOTO_MAX - 16.0;
    }
    let photo_bottom = s.photo.as_ref().map(|_| PAGE_H - MARGIN - PHOTO_MAX);

    l.y -= 18.0;
    for line in wrap(&s.title, 20.0, true, head_width) {
        l.text(MARGIN, 20.0, true, &line);
        l.y -= 24.0;
    }
    if !s.subtitle.is_empty() {
        for line in wrap(&s.subtitle, 9.5, false, head_width) {
            l.text(MARGIN, 9.5, false, &line);
            l.y -= 13.0;
        }
    }
    l.y -= 10.0;

    for section in &s.sections {
        // Text stays beside the photo until it ends.
        let width = |y: f32| {
            if photo_bottom.is_some_and(|b| y > b - 4.0) {
                head_width
            } else {
                full
            }
        };
        l.room(LEADING * 3.0);
        l.y -= 8.0;
        l.text(MARGIN, 13.0, true, &section.heading);
        l.y -= LEADING + 2.0;
        for line in &section.lines {
            match line {
                Line::Fact(label, value) => {
                    let w = width(l.y) - LABEL_W;
                    let parts = wrap(value, BODY, false, w);
                    l.room(LEADING * parts.len().min(3) as f32);
                    l.text(MARGIN, BODY, true, label);
                    for (i, part) in parts.iter().enumerate() {
                        if i > 0 {
                            l.room(LEADING);
                        }
                        l.text(MARGIN + LABEL_W, BODY, false, part);
                        l.y -= LEADING;
                    }
                }
                Line::Text(text) => {
                    for part in wrap(text, BODY, false, width(l.y)) {
                        l.room(LEADING);
                        l.text(MARGIN, BODY, false, &part);
                        l.y -= LEADING;
                    }
                }
            }
        }
    }
    Document {
        pages: l.pages,
        bookmarks: Vec::new(),
        info: vec![
            ("Title".into(), s.title.clone()),
            ("Producer".into(), "Manual Hive".into()),
        ],
    }
    .to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_cuts_long_ones() {
        let lines = wrap(
            "the quick brown fox jumps over the lazy dog",
            10.0,
            false,
            80.0,
        );
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|l| text_width(l, 10.0, false) <= 80.0));
        assert_eq!(
            lines.join(" "),
            "the quick brown fox jumps over the lazy dog"
        );
        let long = "X".repeat(60);
        let lines = wrap(&long, 10.0, false, 80.0);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), long);
        assert_eq!(wrap("", 10.0, false, 80.0), [""]);
        // A 200 000-character word wraps quickly and loses nothing.
        let huge = "x".repeat(200_000);
        let started = std::time::Instant::now();
        let lines = wrap(&huge, 10.0, false, 300.0);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(lines.concat(), huge);
        assert!(lines.iter().all(|l| text_width(l, 10.0, false) <= 300.0));
        assert_eq!(wrap("a\nb", 10.0, false, 80.0), ["a", "b"]);
    }

    #[test]
    fn long_summaries_continue_on_more_pages() {
        let s = Summary {
            title: "Warranty claim".into(),
            subtitle: "test".into(),
            photo: None,
            sections: vec![Section {
                heading: "Fault log".into(),
                lines: (0..120)
                    .map(|i| Line::Fact(format!("2025-01-{:02}", i % 28 + 1), "E24".into()))
                    .collect(),
            }],
        };
        let pdf = render(&s);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-"));
        assert!(text.matches("/Type /Page ").count() >= 2, "several pages");
    }
}
