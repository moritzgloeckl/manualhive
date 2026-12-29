//! Page layouts of the house binder, the handover bundles' binder pages and
//! the continuity kit. The caller gathers the wording (facts,
//! rendered page excerpts, code cards, tasks) and writes the returned pages
//! with [`PdfWriter`](crate::pdfwrite::PdfWriter); this module only lays
//! them out on A4.
//!
//! Every device gets exactly one page: lists that do not fit are cut with
//! an "… N more" line pointing at the QR code, which opens the device in
//! the app. Pages are monochrome (they are printed) and use the PDF base
//! fonts, see [`pdfwrite::printable`](crate::pdfwrite::printable).

use qrcode::{EcLevel, QrCode};

use crate::claimsummary;
use crate::labelsheet::qr_rects;
use crate::pdfwrite::{Image, Item, Page, text_width};

pub(crate) const PAGE_W: f32 = 595.0;
pub(crate) const PAGE_H: f32 = 842.0;
pub(crate) const MARGIN: f32 = 42.0;
/// Lowest baseline of body text (the footer sits below).
pub(crate) const BOTTOM: f32 = 58.0;
pub(crate) const BODY: f32 = 9.5;
pub(crate) const LEADING: f32 = 13.0;
const LABEL_W: f32 = 118.0;
/// Side of a device page's QR code (quiet zone included): about 34 mm.
const QR_SIDE: f32 = 96.0;
/// Pinned page excerpts per row (and per page).
pub const MAX_EXCERPTS: usize = 4;
/// Largest excerpt image (pixels, longer side) worth embedding: about
/// 250 dpi at the printed size; the caller renders within this.
pub const EXCERPT_MAX_PX: (u32, u32) = (420, 600);

/// A pinned page as printed on a device page.
#[derive(Debug, Clone, PartialEq)]
pub struct Excerpt {
    /// The rendered page (`None` when it could not be rendered: a frame
    /// with the page reference is printed instead).
    pub image: Option<Image>,
    /// The pin's title.
    pub title: String,
    /// "Dishwasher manual, p. 4".
    pub page_ref: String,
}

/// An error-code card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLine {
    pub code: String,
    pub meaning: String,
    pub remedy: String,
    /// "p. 12" when the card comes from a manual page.
    pub page_ref: Option<String>,
}

/// One device page.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeviceSheet {
    /// "Kitchen › Under the sink" (or "No location").
    pub location: String,
    pub name: String,
    /// "Bosch SMV4HCX48E".
    pub subtitle: String,
    /// Encoded in the QR code (the device in the app).
    pub url: String,
    pub facts: Vec<(String, String)>,
    pub warranty: Vec<(String, String)>,
    pub excerpts: Vec<Excerpt>,
    pub codes: Vec<CodeLine>,
    /// "Descale — every 3 months — next 2027-01-10".
    pub tasks: Vec<String>,
}

/// The cover.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cover {
    pub household: String,
    /// "House binder", "Handover: Kitchen".
    pub title: String,
    /// "Printed on 2026-12-10".
    pub date_line: String,
    /// The instance (QR code and printed address).
    pub url: String,
    /// Table of contents: label and page reference.
    pub contents: Vec<(String, String)>,
    /// A line under the contents (e.g. "Prices left out.").
    pub note: Option<String>,
}

/// A house essential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Essential {
    pub title: String,
    /// Plain text (Markdown already flattened).
    pub body: String,
    /// "Basement › Boiler room · Boiler manual p. 4".
    pub place: Option<String>,
}

/// The continuity kit's content.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Continuity {
    pub household: String,
    pub date_line: String,
    /// Where the printed binder is.
    pub binder: String,
    /// Where the offline copy is.
    pub offline_copy: String,
    /// Who to call (free text).
    pub contacts: String,
    /// The instance address (also a QR code); empty when unknown.
    pub url: String,
    /// How to reach the instance (free text).
    pub access: String,
    /// Names of the admins.
    pub admins: Vec<String>,
    /// Anything else (free text).
    pub notes: String,
}

/// A text cursor on one page.
pub(crate) struct Cursor {
    pub(crate) page: Page,
    pub(crate) y: f32,
}

impl Cursor {
    pub(crate) fn new() -> Self {
        Cursor {
            page: Page::a4(),
            y: PAGE_H - MARGIN,
        }
    }

    pub(crate) fn text(&mut self, x: f32, size: f32, bold: bool, text: &str) {
        self.page.items.push(Item::Text {
            x,
            y: self.y,
            size,
            bold,
            text: text.to_owned(),
        });
    }

    /// Room left above the footer.
    pub(crate) fn room(&self) -> f32 {
        self.y - BOTTOM
    }

    fn rule(&mut self) {
        self.page.items.push(Item::Rects(vec![[
            MARGIN,
            self.y,
            PAGE_W - 2.0 * MARGIN,
            0.6,
        ]]));
    }

    /// A section heading with a rule under it; `false` (nothing drawn)
    /// when not even the heading and one line fit.
    pub(crate) fn heading(&mut self, text: &str) -> bool {
        if self.room() < 2.0 * LEADING + 14.0 {
            return false;
        }
        self.y -= 10.0;
        self.text(MARGIN, 11.5, true, text);
        self.y -= 5.0;
        self.rule();
        self.y -= LEADING;
        true
    }

    /// Label/value lines; values wrap (at most three lines each). Stops
    /// when the page is full; returns how many entries were left out.
    fn facts(&mut self, facts: &[(String, String)]) -> usize {
        let width = PAGE_W - 2.0 * MARGIN - LABEL_W;
        for (i, (label, value)) in facts.iter().enumerate() {
            let mut parts = wrap(value, BODY, false, width);
            parts.truncate(3);
            let need = LEADING * parts.len() as f32;
            if self.room() < need + LEADING * 0.5 {
                return facts.len() - i;
            }
            self.text(MARGIN, BODY, true, &fit(label, BODY, true, LABEL_W - 6.0));
            for part in parts {
                self.text(MARGIN + LABEL_W, BODY, false, &part);
                self.y -= LEADING;
            }
        }
        0
    }

    /// Paragraph lines; stops when the page is full and says so.
    pub(crate) fn paragraph(&mut self, text: &str, size: f32, max_lines: usize) {
        let lines = wrap(text, size, false, PAGE_W - 2.0 * MARGIN);
        let fits = ((self.room() / LEADING).floor().max(0.0) as usize).min(max_lines);
        let cut = lines.len() > fits;
        for (i, line) in lines.iter().take(fits).enumerate() {
            let line = if cut && i + 1 == fits {
                fit(&format!("{line} …"), size, false, PAGE_W - 2.0 * MARGIN)
            } else {
                line.clone()
            };
            self.text(MARGIN, size, false, &line);
            self.y -= LEADING;
        }
    }

    /// "… and N more" in the remaining room (if any).
    fn more(&mut self, n: usize, what: &str) {
        if n == 0 || self.room() < LEADING * 0.8 {
            return;
        }
        self.text(
            MARGIN,
            BODY - 0.5,
            false,
            &format!("… and {n} more {what} (scan the QR code to see them)"),
        );
        self.y -= LEADING;
    }
}

/// Shortens `text` with an ellipsis to fit `width` points.
pub(crate) fn fit(text: &str, size: f32, bold: bool, width: f32) -> String {
    if text_width(text, size, bold) <= width {
        return text.to_owned();
    }
    // One pass: widths add up character by character.
    let room = width - text_width("…", size, bold);
    let mut buf = [0u8; 4];
    let mut used = 0.0;
    let mut out = String::new();
    for c in text.chars() {
        let w = text_width(c.encode_utf8(&mut buf), size, bold);
        if used + w > room {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

/// User text printed in the binder is capped at this many characters
/// before it is laid out (a page cannot show more anyway).
pub const MAX_TEXT_CHARS: usize = 2000;

/// `text` cut to `max` characters, with "…" when cut.
fn cap(text: &str, max: usize) -> std::borrow::Cow<'_, str> {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]).into(),
        None => text.into(),
    }
}

/// [`claimsummary::wrap`] of the text capped at [`MAX_TEXT_CHARS`].
pub(crate) fn wrap(text: &str, size: f32, bold: bool, width: f32) -> Vec<String> {
    claimsummary::wrap(&cap(text, MAX_TEXT_CHARS), size, bold, width)
}

/// At most `max` wrapped lines; the last one ends in "…" when text was
/// left out.
fn clip_lines(text: &str, size: f32, bold: bool, width: f32, max: usize) -> Vec<String> {
    let mut lines = wrap(text, size, bold, width);
    if lines.len() > max {
        lines.truncate(max);
        if let Some(last) = lines.pop() {
            let last = last.trim_end_matches('…');
            lines.push(fit(&format!("{last}…"), size, bold, width));
        }
    }
    lines
}

/// A QR code for `url` whose square (quiet zone included) has its top-left
/// corner at `(x, top)` and side `side`; `None` when the address is too
/// long to encode.
pub fn qr(url: &str, x: f32, top: f32, side: f32) -> Option<Item> {
    let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M).ok()?;
    let modules = code.width() + 2 * crate::labelsheet::QUIET_ZONE;
    let module = side / modules as f32;
    let quiet = module * crate::labelsheet::QUIET_ZONE as f32;
    Some(Item::Rects(qr_rects(&code, x + quiet, top - quiet, module)))
}

pub(crate) fn footer(page: &mut Page, left: &str, right: &str) {
    page.items.push(Item::Rects(vec![[
        MARGIN,
        BOTTOM - 22.0,
        PAGE_W - 2.0 * MARGIN,
        0.4,
    ]]));
    let size = 7.5;
    let rw = text_width(right, size, false);
    page.items.push(Item::Text {
        x: MARGIN,
        y: BOTTOM - 33.0,
        size,
        bold: false,
        text: fit(left, size, false, PAGE_W - 2.0 * MARGIN - rw - 16.0),
    });
    page.items.push(Item::Text {
        x: PAGE_W - MARGIN - rw,
        y: BOTTOM - 33.0,
        size,
        bold: false,
        text: right.to_owned(),
    });
}

/// The cover page.
pub fn cover_page(c: &Cover) -> Page {
    let mut cur = Cursor::new();
    let full = PAGE_W - 2.0 * MARGIN;
    cur.y -= 60.0;
    for line in &clip_lines(&c.household, 30.0, true, full, 2) {
        cur.text(MARGIN, 30.0, true, line);
        cur.y -= 36.0;
    }
    cur.text(MARGIN, 18.0, false, &fit(&c.title, 18.0, false, full));
    cur.y -= 24.0;
    cur.text(MARGIN, 11.0, false, &c.date_line);
    cur.y -= 40.0;
    // The instance: QR code and address.
    let side = 130.0;
    if !c.url.is_empty()
        && let Some(item) = qr(&c.url, MARGIN - 6.0, cur.y, side)
    {
        cur.page.items.push(item);
        let tx = MARGIN + side + 10.0;
        let tw = full - side - 10.0;
        let mut ty = cur.y - 40.0;
        for (size, bold, text) in [
            (11.0, true, "Open Manual Hive"),
            (9.5, false, "Scan the code or type this address:"),
        ] {
            cur.page.items.push(Item::Text {
                x: tx,
                y: ty,
                size,
                bold,
                text: text.into(),
            });
            ty -= 15.0;
        }
        for line in &clip_lines(&c.url, 10.0, false, tw, 3) {
            cur.page.items.push(Item::Text {
                x: tx,
                y: ty,
                size: 10.0,
                bold: false,
                text: line.clone(),
            });
            ty -= 13.0;
        }
        cur.y -= side + 20.0;
    }
    if !c.contents.is_empty() && cur.heading("Contents") {
        let total = c.contents.len();
        for (i, (label, page)) in c.contents.iter().enumerate() {
            if cur.room() < 2.0 * LEADING && i + 1 < total {
                cur.more(total - i, "sections");
                break;
            }
            let pw = text_width(page, BODY, false);
            cur.text(
                MARGIN,
                BODY,
                false,
                &fit(label, BODY, false, full - pw - 20.0),
            );
            cur.text(PAGE_W - MARGIN - pw, BODY, false, page);
            cur.y -= LEADING;
        }
    }
    if let Some(note) = &c.note {
        cur.y -= 6.0;
        cur.paragraph(note, BODY, 3);
    }
    footer(
        &mut cur.page,
        &format!("{} · {}", c.household, c.title),
        "1",
    );
    cur.page
}

/// The house essentials: as many pages as they need (at least one).
pub fn essentials_pages(items: &[Essential], footer_left: &str, first_page_no: usize) -> Vec<Page> {
    let mut pages = Vec::new();
    let mut cur = Cursor::new();
    let full = PAGE_W - 2.0 * MARGIN;
    let title = |cur: &mut Cursor, cont: bool| {
        let t = if cont {
            "House essentials (continued)"
        } else {
            "House essentials"
        };
        cur.text(MARGIN, 20.0, true, t);
        cur.y -= 18.0;
        if !cont {
            cur.paragraph(
                "Main water shut-off, fuse box, gas valve and the other things everyone in \
                 the home should be able to find.",
                BODY,
                2,
            );
        }
    };
    title(&mut cur, false);
    if items.is_empty() {
        cur.y -= 8.0;
        cur.paragraph(
            "No house essentials recorded yet. Add them in Manual Hive under Manage → House \
             essentials.",
            BODY,
            3,
        );
    }
    for e in items {
        let body = wrap(&e.body, BODY, false, full);
        let need = 2.0 * LEADING + 14.0 + LEADING * body.len().min(4) as f32;
        if cur.room() < need {
            pages.push(std::mem::replace(&mut cur, Cursor::new()).page);
            title(&mut cur, true);
        }
        cur.heading(&e.title);
        if let Some(place) = &e.place {
            cur.text(MARGIN, BODY, true, &fit(place, BODY, true, full));
            cur.y -= LEADING;
        }
        if !e.body.trim().is_empty() {
            cur.paragraph(&e.body, BODY, 40);
        }
    }
    pages.push(cur.page);
    for (i, page) in pages.iter_mut().enumerate() {
        footer(page, footer_left, &(first_page_no + i).to_string());
    }
    pages
}

/// One device's page.
pub fn device_page(d: &DeviceSheet, footer_left: &str, page_no: usize) -> Page {
    let mut cur = Cursor::new();
    let full = PAGE_W - 2.0 * MARGIN;
    let head_w = full - QR_SIDE - 12.0;
    let top = cur.y;
    // QR code to the device, top right, with a caption.
    let qr_x = PAGE_W - MARGIN - QR_SIDE + 6.0;
    if let Some(item) = qr(&d.url, qr_x, top + 6.0, QR_SIDE) {
        cur.page.items.push(item);
        let caption = "Open in Manual Hive";
        let cw = text_width(caption, 7.0, false);
        cur.page.items.push(Item::Text {
            x: qr_x + (QR_SIDE - cw) / 2.0,
            y: top + 6.0 - QR_SIDE - 2.0,
            size: 7.0,
            bold: false,
            text: caption.into(),
        });
    }
    cur.y -= 6.0;
    cur.text(MARGIN, 9.0, false, &fit(&d.location, 9.0, false, head_w));
    cur.y -= 22.0;
    for line in &clip_lines(&d.name, 19.0, true, head_w, 2) {
        cur.text(MARGIN, 19.0, true, line);
        cur.y -= 22.0;
    }
    if !d.subtitle.is_empty() {
        cur.text(MARGIN, 11.0, false, &fit(&d.subtitle, 11.0, false, head_w));
        cur.y -= 14.0;
    }
    cur.y = cur.y.min(top + 6.0 - QR_SIDE - 14.0);

    if !d.facts.is_empty() && cur.heading("Facts") {
        let left = cur.facts(&d.facts);
        cur.more(left, "facts");
    }
    if !d.warranty.is_empty() && cur.heading("Warranty") {
        cur.facts(&d.warranty);
    }
    if !d.excerpts.is_empty() {
        excerpts(&mut cur, &d.excerpts);
    }
    if !d.codes.is_empty() && cur.heading("Error codes") {
        let total = d.codes.len();
        for (i, c) in d.codes.iter().enumerate() {
            let mut text = c.meaning.trim().to_owned();
            if !c.remedy.trim().is_empty() {
                if !text.is_empty() {
                    text.push_str(" — ");
                }
                text.push_str(c.remedy.trim());
            }
            if let Some(p) = &c.page_ref {
                text.push_str(&format!(" ({p})"));
            }
            let mut parts = wrap(&text, BODY, false, full - 70.0);
            parts.truncate(2);
            let need = LEADING * parts.len() as f32;
            // Keep a line for "… and N more" unless this is the last one.
            let reserve = if i + 1 < total { LEADING } else { 0.0 };
            if cur.room() < need + reserve {
                cur.more(total - i, "error codes");
                break;
            }
            cur.text(MARGIN, BODY, true, &fit(&c.code, BODY, true, 64.0));
            for part in parts {
                cur.text(MARGIN + 70.0, BODY, false, &part);
                cur.y -= LEADING;
            }
        }
    }
    if !d.tasks.is_empty() && cur.heading("Maintenance") {
        let total = d.tasks.len();
        for (i, t) in d.tasks.iter().enumerate() {
            let reserve = if i + 1 < total { LEADING } else { 0.0 };
            if cur.room() < LEADING + reserve {
                cur.more(total - i, "tasks");
                break;
            }
            cur.text(
                MARGIN,
                BODY,
                false,
                &fit(&format!("• {t}"), BODY, false, full),
            );
            cur.y -= LEADING;
        }
    }
    footer(&mut cur.page, footer_left, &page_no.to_string());
    cur.page
}

/// The pinned pages: one row of up to [`MAX_EXCERPTS`] rendered pages with
/// their titles and page references.
fn excerpts(cur: &mut Cursor, list: &[Excerpt]) {
    // Thumbnails need room; leave them out rather than squash them.
    if cur.room() < 150.0 || !cur.heading("Pinned pages") {
        return;
    }
    let gap = 12.0;
    let n = MAX_EXCERPTS as f32;
    let cell_w = (PAGE_W - 2.0 * MARGIN - gap * (n - 1.0)) / n;
    let caption_h = 3.0 * 10.5 + 4.0;
    let max_h = (cur.room() - caption_h - LEADING).min(172.0);
    let top = cur.y + 4.0;
    let mut lowest = top;
    for (i, e) in list.iter().take(MAX_EXCERPTS).enumerate() {
        let x = MARGIN + i as f32 * (cell_w + gap);
        let (w, h) = match &e.image {
            Some(img) => {
                let scale =
                    (cell_w / img.width.max(1) as f32).min(max_h / img.height.max(1) as f32);
                (img.width as f32 * scale, img.height as f32 * scale)
            }
            None => (cell_w, max_h.min(cell_w * 1.41)),
        };
        let y = top - h;
        match &e.image {
            Some(img) => cur.page.items.push(Item::Image {
                x,
                y,
                w,
                h,
                image: img.clone(),
            }),
            None => {
                cur.page.items.push(Item::Rects(vec![
                    [x, y, w, 0.6],
                    [x, top - 0.6, w, 0.6],
                    [x, y, 0.6, h],
                    [x + w - 0.6, y, 0.6, h],
                ]));
                cur.page.items.push(Item::Text {
                    x: x + 6.0,
                    y: y + h / 2.0,
                    size: 8.0,
                    bold: false,
                    text: "(not rendered)".into(),
                });
            }
        }
        // A hairline frame around the page.
        cur.page.items.push(Item::Rects(vec![
            [x, y - 0.4, w, 0.4],
            [x, top, w, 0.4],
            [x - 0.4, y, 0.4, h],
            [x + w, y, 0.4, h],
        ]));
        let mut ty = y - 11.0;
        for line in &clip_lines(&e.title, 8.5, true, cell_w, 2) {
            cur.page.items.push(Item::Text {
                x,
                y: ty,
                size: 8.5,
                bold: true,
                text: line.clone(),
            });
            ty -= 10.5;
        }
        cur.page.items.push(Item::Text {
            x,
            y: ty,
            size: 8.0,
            bold: false,
            text: fit(&e.page_ref, 8.0, false, cell_w),
        });
        lowest = lowest.min(ty);
    }
    cur.y = lowest - LEADING - 2.0;
    if list.len() > MAX_EXCERPTS {
        cur.more(list.len() - MAX_EXCERPTS, "pinned pages");
    }
}

/// The continuity kit: one page.
pub fn continuity_page(c: &Continuity) -> Page {
    let mut cur = Cursor::new();
    let full = PAGE_W - 2.0 * MARGIN;
    cur.y -= 18.0;
    cur.text(MARGIN, 22.0, true, "If the admin isn't around");
    cur.y -= 20.0;
    cur.text(
        MARGIN,
        11.0,
        false,
        &fit(
            &format!("{} · {}", c.household, c.date_line),
            11.0,
            false,
            full,
        ),
    );
    cur.y -= 8.0;
    let unset = |s: &str, none: &str| {
        if s.trim().is_empty() {
            none.to_owned()
        } else {
            s.trim().to_owned()
        }
    };
    if cur.heading("Where things are") {
        cur.facts(&[
            ("Printed binder".into(), unset(&c.binder, "Not recorded")),
            (
                "Offline copy".into(),
                unset(&c.offline_copy, "Not recorded"),
            ),
        ]);
    }
    if cur.heading("Who to call") {
        cur.paragraph(&unset(&c.contacts, "Not recorded"), BODY, 10);
    }
    if cur.heading("How to reach Manual Hive") {
        let side = 92.0;
        let start = cur.y;
        let mut text_x = MARGIN;
        if !c.url.is_empty()
            && let Some(item) = qr(&c.url, MARGIN - 5.0, cur.y + 8.0, side)
        {
            cur.page.items.push(item);
            text_x = MARGIN + side + 6.0;
        }
        let tw = PAGE_W - MARGIN - text_x;
        let mut lines: Vec<(bool, String)> = Vec::new();
        if !c.url.is_empty() {
            lines.push((true, "Address".into()));
            lines.extend(
                wrap(&c.url, BODY, false, tw)
                    .into_iter()
                    .map(|l| (false, l)),
            );
        }
        if !c.access.trim().is_empty() {
            lines.extend(
                wrap(c.access.trim(), BODY, false, tw)
                    .into_iter()
                    .take(8)
                    .map(|l| (false, l)),
            );
        }
        if lines.is_empty() {
            lines.push((false, "Not recorded".into()));
        }
        for (bold, line) in lines {
            if cur.room() < LEADING {
                break;
            }
            cur.text(text_x, BODY, bold, &line);
            cur.y -= LEADING;
        }
        if !c.url.is_empty() {
            cur.y = cur.y.min(start + 8.0 - side - 4.0);
        }
    }
    if !c.admins.is_empty() && cur.heading("Admins of this Manual Hive") {
        cur.paragraph(&c.admins.join(", "), BODY, 3);
    }
    if !c.notes.trim().is_empty() && cur.heading("Notes") {
        cur.paragraph(c.notes.trim(), BODY, 30);
    }
    footer(
        &mut cur.page,
        "This sheet holds no sign-in secrets on purpose. Keep those somewhere safe, such as a sealed envelope.",
        "",
    );
    cur.page
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdfwrite::Document;

    fn texts(p: &Page) -> String {
        p.items
            .iter()
            .filter_map(|i| match i {
                Item::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn lowest_text(p: &Page) -> f32 {
        p.items
            .iter()
            .filter_map(|i| match i {
                Item::Text { y, .. } => Some(*y),
                _ => None,
            })
            .fold(f32::MAX, f32::min)
    }

    #[test]
    fn a_crowded_device_still_fits_one_page() {
        let d = DeviceSheet {
            location: "Kitchen".into(),
            name: "Dishwasher".into(),
            subtitle: "Bosch SMV4HCX48E".into(),
            url: "https://manuals.example.com/device/7".into(),
            facts: (0..12)
                .map(|i| (format!("Fact {i}"), "value".into()))
                .collect(),
            warranty: vec![("Until".into(), "2027-01-01 (active)".into())],
            excerpts: (0..6)
                .map(|i| Excerpt {
                    image: None,
                    title: format!("Pin {i}"),
                    page_ref: format!("Manual, p. {i}"),
                })
                .collect(),
            codes: (0..80)
                .map(|i| CodeLine {
                    code: format!("E{i}"),
                    meaning: "Water inlet blocked".into(),
                    remedy: "Clean the filter".into(),
                    page_ref: Some("p. 12".into()),
                })
                .collect(),
            tasks: (0..30).map(|i| format!("Task {i}")).collect(),
        };
        let page = device_page(&d, "Home · House binder", 3);
        let t = texts(&page);
        assert!(t.contains("Dishwasher") && t.contains("SMV4HCX48E"));
        assert!(t.contains("more error codes"), "{t}");
        assert!(t.contains("more pinned pages"), "{t}");
        // Body text stays above the footer.
        let body_low = page
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Text { y, size, .. } if *size > 7.6 => Some(*y),
                _ => None,
            })
            .fold(f32::MAX, f32::min);
        assert!(body_low >= BOTTOM - 1.0, "{body_low}");
        assert!(lowest_text(&page) > 0.0);
        let pdf = Document {
            pages: vec![page],
            ..Default::default()
        }
        .to_bytes();
        assert_eq!(
            String::from_utf8_lossy(&pdf)
                .matches("/Type /Page ")
                .count(),
            1
        );
    }

    #[test]
    fn long_names_are_cut_with_an_ellipsis_and_quickly() {
        let mut d = DeviceSheet {
            location: "Basement › Boiler room".into(),
            name: "Heat pump with a remarkably long and descriptive name that goes on and on \
                   and on until it cannot fit on two lines of the heading at all"
                .into(),
            subtitle: String::new(),
            url: "https://manuals.example.com/device/7".into(),
            facts: Vec::new(),
            warranty: Vec::new(),
            excerpts: Vec::new(),
            codes: Vec::new(),
            tasks: Vec::new(),
        };
        let page = device_page(&d, "Home", 3);
        let heading: Vec<String> = page
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Text { size, text, .. } if *size == 19.0 => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(heading.len(), 2);
        assert!(heading[1].ends_with('…'), "{heading:?}");
        assert!(texts(&page).contains("Basement › Boiler room"));
        // One huge word: capped and laid out fast.
        d.name = "W".repeat(500_000);
        let started = std::time::Instant::now();
        let page = device_page(&d, "Home", 3);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(texts(&page).contains('…'));
        assert_eq!(cap("abc", 2), "ab…");
        assert_eq!(cap("abc", 3), "abc");
    }

    #[test]
    fn essentials_continue_on_more_pages() {
        let items: Vec<Essential> = (0..40)
            .map(|i| Essential {
                title: format!("Essential {i}"),
                body: "Turn the red lever a quarter turn clockwise. ".repeat(4),
                place: Some("Basement".into()),
            })
            .collect();
        let pages = essentials_pages(&items, "Home", 2);
        assert!(pages.len() > 1);
        assert!(texts(&pages[1]).contains("continued"));
        assert_eq!(essentials_pages(&[], "Home", 2).len(), 1);
    }

    #[test]
    fn continuity_holds_the_free_text() {
        let c = Continuity {
            household: "The Millers".into(),
            date_line: "2026-12-10".into(),
            binder: "Kitchen drawer".into(),
            offline_copy: "USB stick in the safe".into(),
            contacts: "Plumber Jo: 0123 456".into(),
            url: "https://manuals.example.com".into(),
            access: "Wi-Fi at home only".into(),
            admins: vec!["Alex".into()],
            notes: "x ".repeat(5000),
        };
        let page = continuity_page(&c);
        let t = texts(&page);
        for s in [
            "Kitchen drawer",
            "USB stick",
            "Plumber Jo",
            "Wi-Fi",
            "Alex",
            "manuals.example.com",
        ] {
            assert!(t.contains(s), "{s}");
        }
        assert!(lowest_text(&page) > 0.0);
    }

    #[test]
    fn long_texts_are_cut_with_an_ellipsis() {
        assert_eq!(fit("short", 10.0, false, 200.0), "short");
        let f = fit(&"W".repeat(100), 10.0, false, 50.0);
        assert!(f.ends_with('…'));
        assert!(text_width(&f, 10.0, false) <= 50.0);
    }
}
