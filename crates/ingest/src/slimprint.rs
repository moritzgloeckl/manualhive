//! The front pages of a slim edition: a cover (device, date,
//! languages, which documents and page ranges are in it, what was left out
//! and why) and the page map back to the originals. The caller assembles
//! them with the imported manual pages ([`crate::pdf::Engine::assemble`]).
//! Laid out on A4 like the house binder (monochrome, PDF base fonts, see
//! [`crate::pdfwrite::printable`]); lists flow onto as many pages as they
//! need.

use crate::binder::{BODY, Cursor, LEADING, MARGIN, PAGE_W, fit, footer, wrap};
use crate::pdfwrite::{Page, text_width};

/// What the cover says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SlimCover {
    /// The device's name.
    pub device: String,
    /// "Bosch WM-3000" (brand and model; may be empty).
    pub subtitle: String,
    /// "Made on 2026-12-16".
    pub date_line: String,
    /// "English, German".
    pub languages: String,
    /// "Safety pages: left out" or "… kept".
    pub safety_line: String,
    /// Included documents: title and what of it ("p. 1–3, 7–62 (118 of
    /// 300 pages)").
    pub included: Vec<(String, String)>,
    /// What was left out and why, one line each.
    pub left_out: Vec<String>,
}

/// One line of the page map: slim pages `slim` come from pages `original`
/// of `document`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapRow {
    /// First and last slim page (1-based, inclusive).
    pub slim: (usize, usize),
    pub document: String,
    /// First and last original page (1-based, inclusive).
    pub original: (i64, i64),
    /// "Pinned: Error codes" (empty for document pages).
    pub note: String,
}

fn range<T: PartialEq + std::fmt::Display>(a: T, b: T) -> String {
    if a == b {
        a.to_string()
    } else {
        format!("{a}–{b}")
    }
}

const FOOTER: &str = "Slim edition";

/// The cover and page map pages (at least one page).
pub fn front_pages(c: &SlimCover, map: &[MapRow]) -> Vec<Page> {
    let full = PAGE_W - 2.0 * MARGIN;
    let mut pages: Vec<Page> = Vec::new();
    let mut cur = Cursor::new();
    cur.text(MARGIN, 11.0, true, "Slim edition");
    cur.y -= 30.0;
    for line in wrap(&c.device, 24.0, true, full).iter().take(2) {
        cur.text(MARGIN, 24.0, true, line);
        cur.y -= 28.0;
    }
    if !c.subtitle.trim().is_empty() {
        cur.text(MARGIN, 14.0, false, &fit(&c.subtitle, 14.0, false, full));
        cur.y -= 20.0;
    }
    for line in [&c.date_line, &c.languages, &c.safety_line] {
        if !line.is_empty() {
            cur.text(MARGIN, 10.5, false, &fit(line, 10.5, false, full));
            cur.y -= 15.0;
        }
    }
    cur.y -= 4.0;
    cur.paragraph(
        "A shortened copy of the manuals for printing. Pinned pages come first and appear \
         only once; the other pages follow in their original order. The page map shows \
         where each page comes from.",
        BODY,
        4,
    );

    // Flowing lists: a heading, then entries; a new page when full.
    let new_page = |cur: &mut Cursor, pages: &mut Vec<Page>, title: &str| {
        pages.push(std::mem::replace(cur, Cursor::new()).page);
        cur.text(MARGIN, 14.0, true, title);
        cur.y -= 8.0;
    };
    let ensure = |cur: &mut Cursor, pages: &mut Vec<Page>, need: f32, title: &str| {
        if cur.room() < need {
            new_page(cur, pages, title);
        }
    };

    ensure(
        &mut cur,
        &mut pages,
        3.0 * LEADING + 14.0,
        "Included (continued)",
    );
    cur.heading("Included");
    if c.included.is_empty() {
        cur.paragraph("No pages.", BODY, 1);
    }
    for (title, what) in &c.included {
        let lines = wrap(what, BODY, false, full - 12.0);
        let need = LEADING * (1 + lines.len().min(4)) as f32;
        ensure(&mut cur, &mut pages, need, "Included (continued)");
        cur.text(MARGIN, BODY, true, &fit(title, BODY, true, full));
        cur.y -= LEADING;
        for line in lines.iter().take(4) {
            cur.text(MARGIN + 12.0, BODY, false, line);
            cur.y -= LEADING;
        }
    }
    if !c.left_out.is_empty() {
        ensure(
            &mut cur,
            &mut pages,
            3.0 * LEADING + 14.0,
            "Left out (continued)",
        );
        cur.heading("Left out");
        for line in &c.left_out {
            let lines = wrap(line, BODY, false, full - 12.0);
            ensure(
                &mut cur,
                &mut pages,
                LEADING * lines.len().min(3) as f32,
                "Left out (continued)",
            );
            for (i, l) in lines.iter().take(3).enumerate() {
                let x = if i == 0 { MARGIN } else { MARGIN + 12.0 };
                let text = if i == 0 {
                    format!("• {l}")
                } else {
                    l.clone()
                };
                cur.text(x, BODY, false, &text);
                cur.y -= LEADING;
            }
        }
    }

    // The page map, as a table.
    let col_doc = MARGIN + 80.0;
    let col_orig = PAGE_W - MARGIN - 90.0;
    let header = |cur: &mut Cursor| {
        cur.text(MARGIN, BODY, true, "Slim pages");
        cur.text(col_doc, BODY, true, "Document");
        cur.text(col_orig, BODY, true, "Original pages");
        cur.y -= LEADING;
    };
    ensure(
        &mut cur,
        &mut pages,
        4.0 * LEADING + 14.0,
        "Page map (continued)",
    );
    cur.heading("Page map");
    header(&mut cur);
    for row in map {
        if cur.room() < LEADING {
            new_page(&mut cur, &mut pages, "Page map (continued)");
            cur.y -= 6.0;
            header(&mut cur);
        }
        let doc = if row.note.is_empty() {
            row.document.clone()
        } else {
            format!("{} · {}", row.note, row.document)
        };
        cur.text(MARGIN, BODY, false, &range(row.slim.0, row.slim.1));
        cur.text(
            col_doc,
            BODY,
            false,
            &fit(&doc, BODY, false, col_orig - col_doc - 10.0),
        );
        let orig = format!("p. {}", range(row.original.0, row.original.1));
        let w = text_width(&orig, BODY, false);
        cur.text(PAGE_W - MARGIN - w, BODY, false, &orig);
        cur.y -= LEADING;
    }
    pages.push(cur.page);
    let total = pages.len();
    for (i, page) in pages.iter_mut().enumerate() {
        footer(
            page,
            &format!("{FOOTER} · {}", c.device),
            &format!("{} / {total}", i + 1),
        );
    }
    pages
}

/// Groups consecutive slim pages that come from consecutive pages of one
/// document (with the same note) into map rows. `pages`: per slim page,
/// the document, its original page and the note.
pub fn map_rows(first_slim: usize, pages: &[(String, i64, String)]) -> Vec<MapRow> {
    let mut rows: Vec<MapRow> = Vec::new();
    for (i, (doc, page, note)) in pages.iter().enumerate() {
        let slim = first_slim + i;
        if let Some(last) = rows.last_mut()
            && last.document == *doc
            && last.note == *note
            && note.is_empty()
            && last.original.1 + 1 == *page
            && last.slim.1 + 1 == slim
        {
            last.slim.1 = slim;
            last.original.1 = *page;
            continue;
        }
        rows.push(MapRow {
            slim: (slim, slim),
            document: doc.clone(),
            original: (*page, *page),
            note: note.clone(),
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdfwrite::Item;

    fn texts(pages: &[Page]) -> Vec<String> {
        pages
            .iter()
            .flat_map(|p| p.items.iter())
            .filter_map(|i| match i {
                Item::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn consecutive_pages_become_one_map_row() {
        let p = |d: &str, n: i64, note: &str| (d.to_owned(), n, note.to_owned());
        let rows = map_rows(
            3,
            &[
                p("Manual", 30, "Pinned: Codes"),
                p("Manual", 31, "Pinned: Filter"),
                p("Manual", 1, ""),
                p("Manual", 2, ""),
                p("Manual", 3, ""),
                p("Manual", 7, ""),
                p("Quick guide", 8, ""),
                p("Quick guide", 9, ""),
            ],
        );
        let got: Vec<(usize, usize, &str, i64, i64, &str)> = rows
            .iter()
            .map(|r| {
                (
                    r.slim.0,
                    r.slim.1,
                    r.document.as_str(),
                    r.original.0,
                    r.original.1,
                    r.note.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (3, 3, "Manual", 30, 30, "Pinned: Codes"),
                (4, 4, "Manual", 31, 31, "Pinned: Filter"),
                (5, 7, "Manual", 1, 3, ""),
                (8, 8, "Manual", 7, 7, ""),
                (9, 10, "Quick guide", 8, 9, ""),
            ]
        );
        assert!(map_rows(1, &[]).is_empty());
    }

    #[test]
    fn the_cover_and_a_long_map_flow_over_pages() {
        let cover = SlimCover {
            device: "Washing machine".into(),
            subtitle: "Acme WM-3000".into(),
            date_line: "Made on 2026-12-16".into(),
            languages: "Languages: English, German".into(),
            safety_line: "Safety pages: left out".into(),
            included: vec![("Manual".into(), "p. 1–3, 7–62 (118 of 300 pages)".into())],
            left_out: vec!["170 pages in French, Spanish and Italian".into()],
        };
        let short = front_pages(&cover, &map_rows(3, &[("Manual".into(), 1, String::new())]));
        assert_eq!(short.len(), 1);
        let t = texts(&short);
        for want in [
            "Washing machine",
            "Acme WM-3000",
            "Included",
            "Left out",
            "Page map",
            "Slim pages",
            "p. 1",
            "1 / 1",
        ] {
            assert!(t.iter().any(|x| x == want), "{want} in {t:?}");
        }
        // 200 single-page rows need further pages, each with the header.
        let many: Vec<(String, i64, String)> = (0..200)
            .map(|i| ("Manual".to_owned(), i * 2 + 1, String::new()))
            .collect();
        let long = front_pages(&cover, &map_rows(5, &many));
        assert!(long.len() >= 3, "{}", long.len());
        let t = texts(&long);
        assert_eq!(t.iter().filter(|x| *x == "Slim pages").count(), long.len());
        assert!(t.iter().any(|x| x == "p. 399"));
        assert!(
            t.iter()
                .any(|x| *x == format!("{} / {}", long.len(), long.len()))
        );
    }
}
