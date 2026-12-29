//! Groups characters with boxes into words with boxes.
//!
//! The word box format is shared by PDF text extraction, OCR and
//! search-hit highlighting: [`WordBox`] with `x, y, w, h` normalized to
//! 0..1 of the displayed page, origin top-left.

use manualhive_db::pages::WordBox;

/// One character as extracted, with its box `[x0, y0, x1, y1]` in display
/// points (page as shown, rotation applied, origin top-left, y down), or
/// `None` (whitespace, generated characters, characters without geometry).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharBox {
    pub ch: char,
    pub rect: Option<[f64; 4]>,
}

/// Most words kept per page (a hostile page could contain millions).
pub const MAX_WORDS_PER_PAGE: usize = 20_000;
/// Longest word kept (characters).
const MAX_WORD_LEN: usize = 200;

fn clamp01(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

/// Rounds to 5 decimals (about 0.01 pt on an A4 page) to keep JSON small.
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

/// Builds a [`WordBox`] from a normalized rectangle, clamped to the page.
pub fn word_box(text: String, rect: [f64; 4]) -> WordBox {
    let (x0, y0) = (clamp01(rect[0]), clamp01(rect[1]));
    let (x1, y1) = (clamp01(rect[2]), clamp01(rect[3]));
    WordBox {
        text,
        x: round5(x0),
        y: round5(y0),
        w: round5((x1 - x0).max(0.0)),
        h: round5((y1 - y0).max(0.0)),
    }
}

/// Splits characters into words at whitespace, and where the next character
/// is not adjacent to the previous one (e.g. the next line starts without a
/// whitespace character in between). Works for any writing direction.
/// `page_w`/`page_h` (points) normalize the boxes to 0..1.
pub fn group_words(chars: &[CharBox], page_w: f64, page_h: f64) -> Vec<WordBox> {
    let (pw, ph) = (page_w.max(1e-6), page_h.max(1e-6));
    let mut words = Vec::new();
    let mut text = String::new();
    let mut len = 0usize;
    let mut rect: Option<[f64; 4]> = None;
    let mut last: Option<[f64; 4]> = None;

    let mut flush = |text: &mut String, rect: &mut Option<[f64; 4]>, len: &mut usize| {
        if let Some(r) = rect.take()
            && !text.is_empty()
            && words.len() < MAX_WORDS_PER_PAGE
        {
            let n = [r[0] / pw, r[1] / ph, r[2] / pw, r[3] / ph];
            words.push(word_box(std::mem::take(text), n));
        }
        text.clear();
        *len = 0;
    };

    for c in chars {
        if c.ch.is_whitespace() || c.ch.is_control() {
            flush(&mut text, &mut rect, &mut len);
            last = None;
            continue;
        }
        if let (Some(r), Some(prev)) = (c.rect, last) {
            let size = |b: [f64; 4]| (b[2] - b[0]).max(b[3] - b[1]);
            let em = size(r).max(size(prev)).max(1e-6);
            let (dx, dy) = (
                (r[0] + r[2] - prev[0] - prev[2]) / 2.0,
                (r[1] + r[3] - prev[1] - prev[3]) / 2.0,
            );
            if (dx * dx + dy * dy).sqrt() > 1.6 * em {
                flush(&mut text, &mut rect, &mut len);
            }
        }
        if len < MAX_WORD_LEN {
            text.push(c.ch);
            len += 1;
        }
        if let Some(r) = c.rect {
            rect = Some(match rect {
                None => r,
                Some(a) => [
                    a[0].min(r[0]),
                    a[1].min(r[1]),
                    a[2].max(r[2]),
                    a[3].max(r[3]),
                ],
            });
            last = Some(r);
        }
    }
    flush(&mut text, &mut rect, &mut len);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Characters 9×20 pt, 10 pt apart (on a 1000 pt page in the tests).
    fn line(s: &str, x: f64, y: f64) -> Vec<CharBox> {
        s.chars()
            .enumerate()
            .map(|(i, ch)| CharBox {
                ch,
                rect: (!ch.is_whitespace()).then(|| {
                    let x0 = x + i as f64 * 10.0;
                    [x0, y, x0 + 9.0, y + 20.0]
                }),
            })
            .collect()
    }

    #[test]
    fn vertical_text_stays_one_word() {
        let chars: Vec<CharBox> = "Rotated"
            .chars()
            .enumerate()
            .map(|(i, ch)| {
                let y0 = 50.0 + i as f64 * 9.0;
                CharBox {
                    ch,
                    rect: Some([900.0, y0, 912.0, y0 + 8.0]),
                }
            })
            .collect();
        let w = group_words(&chars, 1000.0, 1000.0);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].text, "Rotated");
        assert!(w[0].h > w[0].w);
    }

    #[test]
    fn splits_on_whitespace_and_lines() {
        let mut chars = line("Error E24", 100.0, 100.0);
        // Next line without an explicit space/newline character.
        chars.extend(line("Pumpe", 100.0, 200.0));
        let w = group_words(&chars, 1000.0, 1000.0);
        let texts: Vec<&str> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["Error", "E24", "Pumpe"]);
        assert!((w[0].x - 0.1).abs() < 1e-5);
        assert!((w[0].y - 0.1).abs() < 1e-5);
        assert!((w[0].w - 0.049).abs() < 1e-5);
        assert!((w[0].h - 0.02).abs() < 1e-5);
        assert!((w[2].y - 0.2).abs() < 1e-5);
    }

    #[test]
    fn clamps_and_skips_boxless_words() {
        let chars = vec![
            CharBox {
                ch: 'a',
                rect: Some([-0.5, 0.9, 0.1, 1.5]),
            },
            CharBox {
                ch: ' ',
                rect: None,
            },
            CharBox {
                ch: 'b',
                rect: None,
            },
            CharBox {
                ch: '\n',
                rect: None,
            },
            CharBox {
                ch: 'c',
                rect: Some([f64::NAN, 0.1, 0.2, 0.2]),
            },
        ];
        let w = group_words(&chars, 1.0, 1.0);
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].x, w[0].y, w[0].w), (0.0, 0.9, 0.1));
        assert!((w[0].h - 0.1).abs() < 1e-5);
        assert_eq!(w[1].text, "c");
        assert_eq!(w[1].x, 0.0);
    }
}
