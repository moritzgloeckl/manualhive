//! The printed cheat sheet: exactly one A4 or US Letter page per
//! device, laid out from lines the caller has already chosen (only
//! reader-visible ones, see `crates/server/src/cheat.rs`).
//!
//! The page has a heading with a QR code to the device (as on the binder
//! pages and stickers) and the sections in two columns. When everything
//! does not fit, the text gets smaller (three steps), then each line is cut
//! to fewer wrapped lines ending in "… see manual p. N", then the longest
//! sections lose lines from their end, replaced by "… N more: see manual
//! pp. 4, 7" (the pages of the lines left out, or "see the manual" when
//! they are many): the sheet never runs onto a second page. Every line names its
//! manual page.
//!
//! Work is bounded: at most [`MAX_LINES`] lines are laid out, each capped
//! at [`MAX_CHARS`] characters, so a page is a few kilobytes of text items
//! (no images).

use crate::binder::qr;
use crate::claimsummary::wrap;
use crate::pdfwrite::{Item, Page, text_width};

/// Most lines laid out (all sections together).
pub const MAX_LINES: usize = 160;
/// Longest label or text laid out (characters).
pub const MAX_CHARS: usize = 400;

const MARGIN: f32 = 36.0;
const GUTTER: f32 = 18.0;
const QR_SIDE: f32 = 84.0;
/// Room for the footer under the body.
const FOOTER_H: f32 = 26.0;

/// The paper size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
}

impl Paper {
    /// Width and height in points.
    pub fn size(self) -> (f32, f32) {
        match self {
            Paper::A4 => (595.0, 842.0),
            Paper::Letter => (612.0, 792.0),
        }
    }

    pub fn parse(s: &str) -> Option<Paper> {
        match s.to_ascii_lowercase().as_str() {
            "a4" => Some(Paper::A4),
            "letter" => Some(Paper::Letter),
            _ => None,
        }
    }
}

/// One printed line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintLine {
    pub label: String,
    pub text: String,
    /// The manual page (1-based) it comes from.
    pub page_no: i64,
}

/// A section with its heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintSection {
    pub title: String,
    pub lines: Vec<PrintLine>,
    /// Lines the caller left out already.
    pub more: usize,
}

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintSheet {
    pub name: String,
    pub subtitle: String,
    /// Encoded in the QR code (the device in the app); `None` prints none.
    pub url: Option<String>,
    /// "Our home · Printed 2026-12-13".
    pub footer: String,
    pub sections: Vec<PrintSection>,
    pub paper: Paper,
}

/// Type sizes tried in turn: (body size, leading, wrapped lines per item).
const STEPS: &[(f32, f32, usize)] = &[
    (9.0, 11.5, 3),
    (8.0, 10.2, 3),
    (7.2, 9.2, 2),
    (6.6, 8.4, 2),
    (6.6, 8.4, 1),
];

fn cap(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// Shortens `text` with an ellipsis (or `tail`) to fit `width` points.
fn fit(text: &str, size: f32, bold: bool, width: f32, tail: &str) -> String {
    if tail.is_empty() && text_width(text, size, bold) <= width {
        return text.to_owned();
    }
    let room = width - text_width(tail, size, bold) - text_width("…", size, bold);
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
    let out = out.trim_end().to_owned();
    if tail.is_empty() {
        format!("{out}…")
    } else {
        format!("{out}…{tail}")
    }
}

/// A laid-out block: a heading or one item's wrapped lines.
#[derive(Debug, Clone)]
enum Block {
    Heading(String),
    Item { label: String, lines: Vec<String> },
    More(String),
}

impl Block {
    fn height(&self, leading: f32) -> f32 {
        match self {
            Block::Heading(_) => leading * 1.9,
            Block::Item { lines, .. } => leading * lines.len().max(1) as f32 + 1.5,
            Block::More(_) => leading,
        }
    }
}

/// The geometry of the body.
struct Body {
    col_w: f32,
    label_w: f32,
    top: f32,
    bottom: f32,
}

fn item_lines(l: &PrintLine, size: f32, width: f32, max: usize) -> Vec<String> {
    let page = format!(" (p. {})", l.page_no);
    let text = &l.text;
    let full = if text.is_empty() {
        format!("see manual p. {}", l.page_no)
    } else {
        format!("{text}{page}")
    };
    // No more characters than `max` lines can show (the narrowest glyph
    // is about a fifth of the type size): wrapping stays cheap.
    let most = ((width / (size * 0.2)) as usize + 1) * (max + 1);
    let full: String = match full.char_indices().nth(most) {
        Some((i, _)) => full[..i].to_owned(),
        None => full,
    };
    let mut lines = wrap(&full, size, false, width);
    if lines.len() > max {
        lines.truncate(max);
        let last = lines.pop().unwrap_or_default();
        lines.push(fit(
            &last,
            size,
            false,
            width,
            &format!(" see manual p. {}", l.page_no),
        ));
    }
    lines
}

/// Most page numbers a "more" line lists.
const MORE_PAGES: usize = 3;

/// The line that sums up the lines of `s` past the first `k`: the pages
/// they are on when they are few ("… 3 more: see manual pp. 2, 5"), else
/// "see the manual"; `None` when nothing is left out.
fn more_line(s: &PrintSection, k: usize) -> Option<String> {
    let omitted = s.lines.get(k..).unwrap_or_default();
    let left = omitted.len() + s.more;
    if left == 0 {
        return None;
    }
    if omitted.is_empty() {
        return Some(format!("… {left} more: open the device in Manual Hive"));
    }
    let mut pages: Vec<i64> = omitted.iter().map(|l| l.page_no).collect();
    pages.sort_unstable();
    pages.dedup();
    let where_ = match pages.as_slice() {
        [p] if s.more == 0 => format!("see manual p. {p}"),
        ps if s.more == 0 && ps.len() <= MORE_PAGES => format!(
            "see manual pp. {}",
            ps.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        ),
        _ => "see the manual".to_owned(),
    };
    Some(format!("… {left} more: {where_}"))
}

/// The blocks of `sections` at one size, with `keep[i]` lines of section
/// `i` (the rest summed up in a "more" line).
fn blocks(
    sections: &[PrintSection],
    keep: &[usize],
    size: f32,
    max_lines: usize,
    body: &Body,
) -> Vec<Block> {
    let text_w = body.col_w - body.label_w - 4.0;
    let mut out = Vec::new();
    for (s, &k) in sections.iter().zip(keep) {
        if s.lines.is_empty() && s.more == 0 {
            continue;
        }
        out.push(Block::Heading(s.title.clone()));
        for l in s.lines.iter().take(k) {
            out.push(Block::Item {
                label: fit(&l.label, size, true, body.label_w, ""),
                lines: item_lines(l, size, text_w, max_lines),
            });
        }
        if let Some(more) = more_line(s, k) {
            out.push(Block::More(more));
        }
    }
    out
}

/// Places blocks in two columns; `None` when they do not fit. A section
/// heading never ends a column.
fn place(blocks: &[Block], leading: f32, body: &Body) -> Option<Vec<(usize, f32, Block)>> {
    let mut col = 0;
    let mut y = body.top;
    let mut out = Vec::with_capacity(blocks.len());
    for (i, b) in blocks.iter().enumerate() {
        let mut need = b.height(leading);
        if matches!(b, Block::Heading(_))
            && let Some(next) = blocks.get(i + 1)
        {
            need += next.height(leading);
        }
        if y - need < body.bottom {
            col += 1;
            y = body.top;
            if col > 1 {
                return None;
            }
        }
        out.push((col, y, b.clone()));
        y -= b.height(leading);
    }
    Some(out)
}

/// The cheat sheet page.
pub fn page(s: &PrintSheet) -> Page {
    let (pw, ph) = s.paper.size();
    let mut page = Page {
        width: pw,
        height: ph,
        rotate: 0,
        crop: None,
        items: Vec::new(),
    };
    let full = pw - 2.0 * MARGIN;
    let top = ph - MARGIN;
    let head_w = full - QR_SIDE - 12.0;
    let mut text = |x: f32, y: f32, size: f32, bold: bool, t: String| {
        page.items.push(Item::Text {
            x,
            y,
            size,
            bold,
            text: t,
        });
    };
    // Heading and QR code.
    text(MARGIN, top - 4.0, 8.0, false, "Cheat sheet".into());
    let mut y = top - 24.0;
    for line in wrap(&cap(&s.name), 17.0, true, head_w).into_iter().take(2) {
        text(MARGIN, y, 17.0, true, fit(&line, 17.0, true, head_w, ""));
        y -= 20.0;
    }
    if !s.subtitle.trim().is_empty() {
        text(
            MARGIN,
            y,
            10.0,
            false,
            fit(&cap(&s.subtitle), 10.0, false, head_w, ""),
        );
        y -= 14.0;
    }
    let mut body_top = y - 4.0;
    if let Some(url) = &s.url {
        let qr_x = pw - MARGIN - QR_SIDE + 6.0;
        if let Some(item) = qr(url, qr_x, top + 6.0, QR_SIDE) {
            page.items.push(item);
            let caption = "Scan to open in Manual Hive";
            let cw = text_width(caption, 6.5, false);
            page.items.push(Item::Text {
                x: qr_x + (QR_SIDE - cw) / 2.0,
                y: top + 6.0 - QR_SIDE - 1.0,
                size: 6.5,
                bold: false,
                text: caption.into(),
            });
            body_top = body_top.min(top - QR_SIDE - 4.0);
        }
    }
    page.items
        .push(Item::Rects(vec![[MARGIN, body_top + 4.0, full, 0.6]]));

    // Bounded input: at most MAX_LINES lines in all.
    let mut budget = MAX_LINES;
    let sections: Vec<PrintSection> = s
        .sections
        .iter()
        .map(|sec| {
            let take = sec.lines.len().min(budget);
            budget -= take;
            PrintSection {
                title: sec.title.clone(),
                lines: sec.lines[..take]
                    .iter()
                    .map(|l| PrintLine {
                        label: cap(&l.label),
                        text: cap(&l.text),
                        page_no: l.page_no,
                    })
                    .collect(),
                more: sec.more + (sec.lines.len() - take),
            }
        })
        .collect();

    let col_w = (full - GUTTER) / 2.0;
    let body = Body {
        col_w,
        label_w: (col_w * 0.32).min(110.0),
        top: body_top - 10.0,
        bottom: MARGIN + FOOTER_H,
    };
    let all: Vec<usize> = sections.iter().map(|s| s.lines.len()).collect();
    let mut chosen = None;
    for &(size, leading, max_lines) in STEPS {
        let b = blocks(&sections, &all, size, max_lines, &body);
        if let Some(placed) = place(&b, leading, &body) {
            chosen = Some((size, leading, placed));
            break;
        }
    }
    let (size, leading, placed) = match chosen {
        Some(c) => c,
        None => {
            // Smallest type, one line each: the longest sections lose
            // lines from their end (every section is cut to at most `c`
            // lines, the largest `c` that fits, found by bisection).
            let &(size, leading, max_lines) = STEPS.last().unwrap_or(&(6.6, 8.4, 1));
            let keep_at = |c: usize| -> Vec<usize> { all.iter().map(|&n| n.min(c)).collect() };
            let fits = |c: usize| {
                place(
                    &blocks(&sections, &keep_at(c), size, max_lines, &body),
                    leading,
                    &body,
                )
            };
            let (mut lo, mut hi) = (0usize, all.iter().copied().max().unwrap_or(0));
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if fits(mid).is_some() {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            (size, leading, fits(lo).unwrap_or_default())
        }
    };
    for (col, y, b) in placed {
        let x = MARGIN + col as f32 * (col_w + GUTTER);
        match b {
            Block::Heading(t) => {
                let y = y - leading * 1.2;
                page.items.push(Item::Text {
                    x,
                    y,
                    size: size + 2.0,
                    bold: true,
                    text: fit(&t, size + 2.0, true, col_w, ""),
                });
                page.items.push(Item::Rects(vec![[x, y - 3.0, col_w, 0.5]]));
            }
            Block::Item { label, lines } => {
                let mut ly = y - leading;
                page.items.push(Item::Text {
                    x,
                    y: ly,
                    size,
                    bold: true,
                    text: label,
                });
                for l in lines {
                    page.items.push(Item::Text {
                        x: x + body.label_w + 4.0,
                        y: ly,
                        size,
                        bold: false,
                        text: l,
                    });
                    ly -= leading;
                }
            }
            Block::More(t) => page.items.push(Item::Text {
                x,
                y: y - leading,
                size: size - 0.5,
                bold: false,
                text: fit(&t, size - 0.5, false, col_w, ""),
            }),
        }
    }
    // Footer.
    page.items
        .push(Item::Rects(vec![[MARGIN, MARGIN + 12.0, full, 0.4]]));
    page.items.push(Item::Text {
        x: MARGIN,
        y: MARGIN + 2.0,
        size: 7.0,
        bold: false,
        text: fit(
            &format!(
                "{} · Every line names its manual page. Check the manual before you act.",
                s.footer
            ),
            7.0,
            false,
            full,
            "",
        ),
    });
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdfwrite::Document;

    fn texts(p: &Page) -> Vec<(f32, f32, String)> {
        p.items
            .iter()
            .filter_map(|i| match i {
                Item::Text { x, y, text, .. } => Some((*x, *y, text.clone())),
                _ => None,
            })
            .collect()
    }

    fn sheet(n: usize, text: &str, paper: Paper) -> PrintSheet {
        PrintSheet {
            name: "Washing machine".into(),
            subtitle: "Acme WX-7".into(),
            url: Some("https://manuals.example.com/device/7".into()),
            footer: "Our home".into(),
            paper,
            sections: ["Key functions", "Error codes", "Maintenance", "Consumables"]
                .iter()
                .map(|t| PrintSection {
                    title: (*t).into(),
                    lines: (0..n)
                        .map(|i| PrintLine {
                            label: format!("E{i:02}"),
                            text: text.into(),
                            page_no: 2 + i as i64 % 3,
                        })
                        .collect(),
                    more: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn a_small_sheet_keeps_the_largest_type() {
        let p = page(&sheet(3, "Pump blocked — clean the filter", Paper::A4));
        let t = texts(&p);
        assert!(
            t.iter()
                .any(|(_, _, s)| s.contains("Pump blocked") && s.contains("(p. 2)"))
        );
        assert!(!t.iter().any(|(_, _, s)| s.contains("more")));
        assert_eq!(p.width, 595.0);
    }

    #[test]
    fn a_crowded_sheet_stays_on_one_page_within_the_margins() {
        for paper in [Paper::A4, Paper::Letter] {
            let p = page(&sheet(
                80,
                &"Clean the filter and the drain pump, then restart. ".repeat(6),
                paper,
            ));
            let (w, h) = paper.size();
            assert_eq!((p.width, p.height), (w, h));
            for (x, y, s) in texts(&p) {
                assert!(y >= MARGIN - 0.5 && y <= h, "{y} {s}");
                assert!(
                    x >= MARGIN - 0.5 && x + text_width(&s, 6.6, false) <= w,
                    "{s}"
                );
            }
            let t = texts(&p);
            assert!(
                t.iter()
                    .any(|(_, _, s)| s.contains("more: see manual pp. 2, 3, 4")),
                "lines left out with the pages they are on"
            );
            assert!(t.iter().any(|(_, _, s)| s.contains("see manual p.")));
            let pdf = Document {
                pages: vec![p],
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
    }

    #[test]
    fn more_lines_name_every_page_left_out_or_none() {
        let line = |p: i64| PrintLine {
            label: "E1".into(),
            text: "x".into(),
            page_no: p,
        };
        let sec = |pages: &[i64], more: usize| PrintSection {
            title: "Error codes".into(),
            lines: pages.iter().map(|&p| line(p)).collect(),
            more,
        };
        assert_eq!(more_line(&sec(&[2, 3], 0), 2), None);
        assert_eq!(
            more_line(&sec(&[2, 7], 0), 1).as_deref(),
            Some("… 1 more: see manual p. 7")
        );
        assert_eq!(
            more_line(&sec(&[2, 9, 7, 9], 0), 1).as_deref(),
            Some("… 3 more: see manual pp. 7, 9")
        );
        assert_eq!(
            more_line(&sec(&[2, 3, 4, 5, 6], 0), 1).as_deref(),
            Some("… 4 more: see the manual"),
            "too many pages to list"
        );
        assert_eq!(
            more_line(&sec(&[2, 3], 4), 1).as_deref(),
            Some("… 5 more: see the manual"),
            "lines whose pages are not known"
        );
        assert_eq!(
            more_line(&sec(&[2], 4), 1).as_deref(),
            Some("… 4 more: open the device in Manual Hive")
        );
    }

    #[test]
    fn huge_input_is_bounded_and_quick() {
        let started = std::time::Instant::now();
        let p = page(&sheet(5000, &"W".repeat(100_000), Paper::Letter));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(p.items.len() < 2000, "{}", p.items.len());
    }
}
