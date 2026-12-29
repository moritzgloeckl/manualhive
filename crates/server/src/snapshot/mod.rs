//! Snapshots of web manuals: one fetched HTML page turned into a
//! self-contained, script-free copy.
//!
//! The copy is made from the single user-triggered request; nothing the
//! page refers to is fetched. [`sanitize`] parses the page with html5ever
//! (through `ammonia`, the way a browser parses it) and keeps only an
//! allow-list of plain document elements and attributes:
//! - no scripts, style elements, noscript, frames, forms, objects, templates,
//!   `base`, `meta` or `link`; `svg` and `math` are removed with their
//!   whole content (foreign content parses differently and is the classic
//!   sanitizer bypass);
//! - no event handlers or other attributes outside the allow-list; URLs
//!   only with `http`, `https` or `mailto` (made absolute against the
//!   page's address), links get `rel="noopener noreferrer"`;
//! - inline `style` attributes keep only a list of layout/typography
//!   properties, and never `url(`, `expression(` or CSS escapes;
//! - comments, processing instructions and doctypes are dropped.
//!
//! html5ever's time and memory on hostile markup cannot be predicted (deep
//! nesting, re-opened formatting elements and huge attribute lists all
//! blow up), so the server never runs it in its own process: [`isolate`]
//! runs [`sanitize`] in a `manualhive sanitize` child with memory, CPU and
//! wall-clock limits. When the child fails, [`text_only`] saves just the
//! page's text, extracted in one linear pass without building a tree.
//!
//! The result starts with its own `<meta>` CSP (`default-src 'none'`,
//! inline styles only), so even a copy opened from the readable mirror or
//! the export cannot run a script or load anything; the server
//! additionally serves it with `Content-Security-Policy: sandbox`.

use std::collections::{HashMap, HashSet};

pub mod isolate;

/// The CSP embedded in every snapshot (and sent with it, plus `sandbox`).
pub const SNAPSHOT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// A sanitized page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sanitized {
    /// The complete, script-free HTML document (UTF-8).
    pub html: String,
    /// The page's `<title>`, if any.
    pub title: Option<String>,
    /// The page's readable text (for search).
    pub text: String,
    /// Set when only the text could be saved (and why); shown at the top
    /// of the copy too.
    pub notice: Option<String>,
}

/// Elements kept (everything else is unwrapped, or dropped with its
/// content when listed in [`DROP_WITH_CONTENT`]).
const TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "nav",
    "ol",
    "p",
    "pre",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];
/// Elements removed with everything inside them.
const DROP_WITH_CONTENT: &[&str] = &[
    "script",
    "style",
    "title",
    "template",
    "iframe",
    "frame",
    "frameset",
    "noframes",
    "noembed",
    "noscript",
    "object",
    "embed",
    "applet",
    "svg",
    "math",
    "select",
    "textarea",
    "button",
    "input",
    "audio",
    "video",
    "canvas",
    "dialog",
    "portal",
    "xmp",
    "plaintext",
];
/// Attributes allowed on every kept element.
const GENERIC_ATTRS: &[&str] = &["lang", "title", "dir", "style"];
/// Inline CSS properties kept in `style` attributes (none can load a URL).
const STYLE_PROPERTIES: &[&str] = &[
    "color",
    "background-color",
    "font-weight",
    "font-style",
    "font-size",
    "font-family",
    "font-variant",
    "text-align",
    "text-decoration",
    "text-transform",
    "text-indent",
    "line-height",
    "letter-spacing",
    "white-space",
    "vertical-align",
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border",
    "border-top",
    "border-right",
    "border-bottom",
    "border-left",
    "border-color",
    "border-style",
    "border-width",
    "border-collapse",
    "border-spacing",
    "width",
    "height",
    "max-width",
    "min-width",
    "display",
    "float",
    "clear",
    "list-style-type",
];

/// Elements after which the readable text gets a line break.
const BLOCK: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "table",
    "ul",
    "ol",
    "dt",
    "dd",
    "pre",
    "blockquote",
    "header",
    "footer",
    "td",
    "th",
];

/// Decodes a page to UTF-8: byte-order mark, then the `Content-Type`
/// charset, then a `<meta charset>` in the first 2 KiB, else UTF-8
/// (windows-1252 when the bytes are not valid UTF-8).
pub fn decode(bytes: &[u8], content_type: &str) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc
            .decode_without_bom_handling(&bytes[bom..])
            .0
            .into_owned();
    }
    let label = charset_param(content_type).or_else(|| meta_charset(bytes));
    let enc = label
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    // A page labelled UTF-16 without BOM is read as UTF-8 (as browsers do).
    let enc = if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
        encoding_rs::UTF_8
    } else {
        enc
    };
    if enc == encoding_rs::UTF_8 {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
        }
    } else {
        enc.decode_without_bom_handling(bytes).0.into_owned()
    }
}

fn charset_param(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches('"').trim_matches('\'').to_owned())
    })
}

fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_ascii_lowercase();
    let at = head.find("charset=")?;
    let rest = head[at + 8..].trim_start_matches(['"', '\'']);
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    let label = &rest[..end];
    (!label.is_empty()).then(|| label.to_owned())
}

/// Decodes the character references of an attribute value or text: numeric
/// ones and the common named ones (others stay as written).
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .map_or(rest.len(), |e| e + 1);
        let name = &rest[1..end];
        let has_semi = rest[end..].starts_with(';');
        let decoded = if let Some(num) = name.strip_prefix('#') {
            let v = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            // NUL, surrogates and out-of-range values become U+FFFD, as
            // the HTML parser does.
            v.map(|v| {
                char::from_u32(v)
                    .filter(|&c| c != '\0')
                    .unwrap_or('\u{fffd}')
            })
        } else {
            match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                "colon" if has_semi => Some(':'),
                "Tab" if has_semi => Some('\t'),
                "NewLine" if has_semi => Some('\n'),
                _ => None,
            }
        };
        match decoded {
            Some(c) if !name.is_empty() => {
                out.push(c);
                rest = &rest[end + usize::from(has_semi)..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn escape_attr(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Finds `</name` (ASCII case-insensitive) in `s`; returns its byte offset.
fn find_end_tag(s: &str, name: &str) -> Option<usize> {
    let needle = format!("</{name}");
    let bytes = s.as_bytes();
    let n = needle.len();
    (0..bytes.len().saturating_sub(n - 1)).find(|&i| {
        bytes[i..i + n].eq_ignore_ascii_case(needle.as_bytes())
            && bytes
                .get(i + n)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
    })
}

/// Attributes of a tag: lowercase names, raw values.
type Attrs = Vec<(String, Option<String>)>;

/// Parses a tag starting after `<` (or `</`). Returns the name (lowercase),
/// the attributes (lowercase names, raw values) and the bytes consumed up
/// to and including `>`.
fn parse_tag(s: &str) -> Option<(String, Attrs, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let name = s[..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b'>' {
            return Some((name, attrs, i + 1));
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'>' | b'=' | b'/') {
            i += 1;
        }
        // A lone '=' or other junk: consume one byte to make progress.
        if i == start {
            i += 1;
            continue;
        }
        let aname = s[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vstart = i + 1;
                let vend = s[vstart..].find(q as char).map(|e| vstart + e)?;
                value = Some(s[vstart..vend].to_owned());
                i = vend + 1;
            } else {
                let vstart = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = Some(s[vstart..i].to_owned());
            }
        }
        attrs.push((aname, value));
    }
}

fn push_text(text: &mut String, raw: &str) {
    let decoded = decode_entities(raw);
    for word in decoded.split(|c: char| c.is_whitespace()) {
        if word.is_empty() {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push(' ');
        }
        text.push_str(word);
    }
}

fn line_break(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// The page's `<title>` text (first one), whitespace collapsed, at most
/// 200 characters. Text only: never used as markup.
fn page_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<title") {
        let at = from + i + "<title".len();
        match lower.as_bytes().get(at) {
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') => {
                let open_end = at + lower[at..].find('>')? + 1;
                let end = find_end_tag(&html[open_end..], "title")?;
                let t = decode_entities(&html[open_end..open_end + end])
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                return (!t.is_empty()).then(|| t.chars().take(200).collect());
            }
            _ => from = at,
        }
    }
    None
}

/// Readable text of sanitized (well-formed, serialized) markup.
fn readable_text(clean: &str) -> String {
    let mut text = String::new();
    let mut rest = clean;
    while let Some(lt) = rest.find('<') {
        push_text(&mut text, &rest[..lt]);
        let tag = rest[lt + 1..].trim_start_matches('/');
        let Some((name, _, used)) = parse_tag(tag) else {
            rest = "";
            break;
        };
        if BLOCK.contains(&name.as_str()) {
            line_break(&mut text);
        }
        rest = &tag[used..];
    }
    push_text(&mut text, rest);
    text.trim().to_owned()
}

/// Whether an inline style is free of anything that could load or run.
fn safe_style(v: &str) -> bool {
    let probe: String = v
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    !(probe.contains("url(")
        || probe.contains("expression(")
        || probe.contains("javascript:")
        || probe.contains("image(")
        || probe.contains("image-set(")
        || probe.contains("cross-fade(")
        || probe.contains('\\')
        || probe.contains("@import"))
}

/// Elements whose content the text-only extract leaves out (raw text in
/// HTML, or never readable text).
const SKIP_CONTENT: &[&str] = &[
    "script", "style", "title", "textarea", "xmp", "iframe", "noembed", "noframes", "noscript",
    "template",
];
/// Most characters of text a text-only extract keeps.
pub const TEXT_ONLY_MAX_CHARS: usize = 4 * 1024 * 1024;

fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// Scans a tag after its name: returns the offset just past `>` (or the
/// end). Follows the HTML tokenizer's attribute states, so quoted `>` do
/// not end the tag. Linear: every byte is looked at once.
fn skip_tag(b: &[u8], mut i: usize) -> usize {
    while i < b.len() {
        match b[i] {
            b'>' => return i + 1,
            c if c == b'/' || is_space(c) => i += 1,
            _ => {
                // Attribute name (a leading '=' is part of it).
                i += 1;
                while i < b.len() && !is_space(b[i]) && !matches!(b[i], b'/' | b'>' | b'=') {
                    i += 1;
                }
                while i < b.len() && is_space(b[i]) {
                    i += 1;
                }
                if i < b.len() && b[i] == b'=' {
                    i += 1;
                    while i < b.len() && is_space(b[i]) {
                        i += 1;
                    }
                    match b.get(i) {
                        Some(&q @ (b'"' | b'\'')) => {
                            i += 1;
                            while i < b.len() && b[i] != q {
                                i += 1;
                            }
                            i += 1;
                        }
                        _ => {
                            while i < b.len() && !is_space(b[i]) && b[i] != b'>' {
                                i += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    b.len()
}

/// The end of a comment whose body starts at `body`: just past the first
/// `-->` or `--!>` (one forward scan), or `None` when it never ends.
fn comment_end(b: &[u8], body: usize) -> Option<usize> {
    // `<!-->` and `<!--->` are empty comments.
    if b[body..].starts_with(b">") {
        return Some(body + 1);
    }
    if b[body..].starts_with(b"->") {
        return Some(body + 2);
    }
    let mut i = body;
    while i + 2 < b.len() {
        if b[i] == b'-' && b[i + 1] == b'-' {
            if b[i + 2] == b'>' {
                return Some(i + 3);
            }
            if b[i + 2] == b'!' && b.get(i + 3) == Some(&b'>') {
                return Some(i + 4);
            }
        }
        i += 1;
    }
    None
}

/// The readable text of raw, untrusted markup without building a tree:
/// one forward pass that drops tags, comments and the content of
/// [`SKIP_CONTENT`] elements, decodes character references, collapses
/// white space and breaks lines after block elements. Linear in the input
/// (every byte is scanned a bounded number of times) and stops after
/// [`TEXT_ONLY_MAX_CHARS`] characters. Used when the sanitiser child fails.
pub fn text_extract(html: &str) -> String {
    let b = html.as_bytes();
    let mut text = String::new();
    let mut i = 0;
    while text.len() < TEXT_ONLY_MAX_CHARS {
        let Some(lt) = b[i..].iter().position(|&c| c == b'<').map(|p| i + p) else {
            push_text(&mut text, &html[i..]);
            break;
        };
        push_text(&mut text, &html[i..lt]);
        let rest = &b[lt..];
        if rest.starts_with(b"<!--") {
            match comment_end(b, lt + 4) {
                Some(e) => i = e,
                None => break,
            }
            continue;
        }
        let closing = rest.starts_with(b"</");
        let name_at = lt + if closing { 2 } else { 1 };
        if !b.get(name_at).is_some_and(u8::is_ascii_alphabetic) {
            if rest.starts_with(b"<!") || rest.starts_with(b"<?") || closing {
                // Doctype, bogus comment, CDATA: up to the next `>`.
                match b[lt..].iter().position(|&c| c == b'>') {
                    Some(e) => i = lt + e + 1,
                    None => break,
                }
            } else {
                push_text(&mut text, "<");
                i = lt + 1;
            }
            continue;
        }
        let mut j = name_at;
        while j < b.len() && !is_space(b[j]) && !matches!(b[j], b'/' | b'>') {
            j += 1;
        }
        let name = html[name_at..j].to_ascii_lowercase();
        i = skip_tag(b, j);
        if BLOCK.contains(&name.as_str()) {
            line_break(&mut text);
        }
        if closing {
            continue;
        }
        if name == "plaintext" {
            push_text(&mut text, &html[i..]);
            break;
        }
        if SKIP_CONTENT.contains(&name.as_str()) {
            match find_end_tag(&html[i..], &name) {
                Some(e) => i += e,
                None => break,
            }
        }
    }
    if text.len() > TEXT_ONLY_MAX_CHARS {
        let mut cut = TEXT_ONLY_MAX_CHARS;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text.trim().to_owned()
}

fn escape_text(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The header every saved copy starts with: doctype, charset, the CSP and
/// a comment naming the source.
fn header(source_url: &url::Url, saved_at: &str, what: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n\
         <meta name=\"referrer\" content=\"no-referrer\">\n\
         <!-- Saved by Manual Hive from {comment} on {saved_at}; {what}. -->\n",
        csp = escape_attr(SNAPSHOT_CSP),
        comment = source_url
            .as_str()
            .replace("--", "%2D%2D")
            .replace('>', "%3E"),
        saved_at = saved_at.replace("--", "").replace('>', ""),
    )
}

/// The text-only copy of a page the sanitiser could not handle: the
/// readable text ([`text_extract`]) as escaped paragraphs under a visible
/// notice saying why the layout was not kept. Builds no tree; linear.
pub fn text_only(html: &str, source: &url::Url, saved_at: &str, reason: &str) -> Sanitized {
    let mut source_url = source.clone();
    source_url.set_fragment(None);
    let text = text_extract(html);
    let notice = format!("Only the text of this page was saved: {reason}.");
    let mut out = header(&source_url, saved_at, "text only");
    out.push_str("<p style=\"font-weight:bold\">");
    out.push_str(&escape_text(&notice));
    out.push_str("</p>\n");
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        out.push_str("<p>");
        out.push_str(&escape_text(line));
        out.push_str("</p>\n");
    }
    Sanitized {
        html: out,
        title: page_title(html),
        text,
        notice: Some(notice),
    }
}

/// Sanitizes `html` fetched from `source` (see the module docs) in this
/// process. The server never calls this directly: it runs in the
/// resource-limited `manualhive sanitize` child ([`isolate`]), because
/// html5ever's time and memory on hostile markup cannot be bounded
/// up front.
pub fn sanitize(html: &str, source: &url::Url, saved_at: &str) -> Sanitized {
    let mut source_url = source.clone();
    source_url.set_fragment(None);
    let mut tag_attributes: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (tag, attrs) in [
        ("a", &["href", "hreflang"][..]),
        ("img", &["src", "alt", "width", "height"][..]),
        ("td", &["colspan", "rowspan", "align", "valign"][..]),
        (
            "th",
            &["colspan", "rowspan", "align", "valign", "scope"][..],
        ),
        ("col", &["span", "width"][..]),
        ("colgroup", &["span", "width"][..]),
        ("ol", &["start", "type", "reversed"][..]),
        ("li", &["value"][..]),
        (
            "table",
            &["border", "cellpadding", "cellspacing", "width"][..],
        ),
        ("blockquote", &["cite"][..]),
        ("q", &["cite"][..]),
        ("del", &["cite", "datetime"][..]),
        ("ins", &["cite", "datetime"][..]),
        ("time", &["datetime"][..]),
        ("details", &["open"][..]),
    ] {
        tag_attributes.insert(tag, attrs.iter().copied().collect());
    }
    let body = ammonia::Builder::empty()
        .tags(TAGS.iter().copied().collect())
        .clean_content_tags(DROP_WITH_CONTENT.iter().copied().collect())
        .generic_attributes(GENERIC_ATTRS.iter().copied().collect())
        .tag_attributes(tag_attributes)
        .filter_style_properties(STYLE_PROPERTIES.iter().copied().collect())
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .url_relative(ammonia::UrlRelative::RewriteWithBase(source_url.clone()))
        .link_rel(Some("noopener noreferrer"))
        .strip_comments(true)
        .attribute_filter(|_tag, attr, value| {
            if attr == "style" && !safe_style(value) {
                None
            } else {
                Some(value.into())
            }
        })
        .clean(html)
        .to_string();
    let header = header(&source_url, saved_at, "scripts removed");
    Sanitized {
        text: readable_text(&body),
        title: page_title(html),
        html: header + &body,
        notice: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(html: &str) -> Sanitized {
        sanitize(
            html,
            &url::Url::parse("https://example.com/manual/page.html").unwrap(),
            "2026-12-10",
        )
    }

    /// The body (after our header, which has the one meta CSP).
    fn body(s: &Sanitized) -> String {
        let at = s.html.find("-->\n").unwrap() + 4;
        s.html[at..].to_ascii_lowercase()
    }

    #[test]
    fn scripts_handlers_and_dangerous_urls_are_removed() {
        let s = clean(
            "<html><head><title>Boiler  manual</title><script>alert(1)</script>\
             <SCRIPT type=module>evil()</SCRIPT  ><base href=\"https://evil.example/\">\
             <meta http-equiv=refresh content=\"0;url=javascript:alert(1)\"></head>\
             <body onload=\"x()\"><h1 onclick='y()'>Descaling</h1>\
             <a href=\"javascript:alert(1)\">a</a><a href=\" jav&#x61;script&colon;x\">b</a>\
             <a href=\"/relative\">c</a><img src=\"data:image/png;base64,AAAA\" onerror=z()>\
             <img src=\"data:text/html,<script>\"><iframe src=x>inner</iframe>\
             <svg><script>bad()</script><a xlink:href=\"javascript:1\">s</a></svg>\
             <noscript><p>Shown without scripts</p></noscript>\
             <form action=\"https://x\"><button formaction=\"javascript:1\">go</button></form>\
             <object data=x>fallback</object><!-- <script>c()</script> --></body></html>",
        );
        let h = body(&s);
        for bad in [
            "<script",
            "alert",
            "evil",
            "onload",
            "onclick",
            "onerror",
            "javascript",
            "<iframe",
            "inner",
            "bad()",
            "refresh",
            "formaction",
            "<form",
            "<object",
            "data:",
            "c()",
        ] {
            assert!(!h.contains(bad), "{bad} left in {}", s.html);
        }
        assert!(h.contains("<h1>descaling</h1>"), "{}", s.html);
        // Relative links are made absolute; links never pass the opener.
        assert!(
            h.contains(
                "<a href=\"https://example.com/relative\" rel=\"noopener noreferrer\">c</a>"
            ),
            "{h}"
        );
        // `noscript` is dropped: html5ever parses it as text (scripting on).
        assert!(!h.contains("shown without scripts"), "{h}");
        assert_eq!(s.html.matches("<meta http-equiv").count(), 1);
        assert!(
            s.html.contains("content-security-policy")
                || s.html.contains("Content-Security-Policy")
        );
        assert_eq!(s.title.as_deref(), Some("Boiler manual"));
        assert!(s.text.contains("Descaling"), "{}", s.text);
        assert!(!s.text.contains("alert"));
        assert!(
            !s.text.contains("Boiler manual"),
            "the title is not body text"
        );
    }

    #[test]
    fn styles_and_text_survive() {
        let s = clean(
            "<style>p { color: red }</style  ><p class=\"x\" style=\"color: red; position: fixed\">\
             Fill &amp; rinse</p><p>Step&nbsp;2 &lt;3&gt;</p><table><tr><td>cell</td></tr></table> 1 < 2",
        );
        let b = body(&s);
        assert!(!b.contains("<style"), "{b}");
        assert!(
            b.contains("<p style=\"color:red\">fill &amp; rinse</p>"),
            "{b}"
        );
        assert!(b.contains("&lt;3&gt;"));
        assert!(b.contains("1 &lt; 2"));
        assert!(s.text.starts_with("Fill & rinse\nStep"), "{}", s.text);
        assert!(s.text.contains("cell"));
    }

    #[test]
    fn unterminated_markup_is_harmless() {
        let s = clean("<p>ok</p><script>never closed");
        assert!(!s.html.contains("never"));
        let s = clean("<p>ok</p><a href=\"x");
        assert!(body(&s).starts_with("<p>ok</p>"), "{}", s.html);
        assert_eq!(clean("<title>A &amp; B").title, None);
        assert_eq!(
            clean("<TITLE >A &amp;  B</title>").title.as_deref(),
            Some("A & B")
        );
    }

    #[test]
    fn text_extract_is_linear_and_drops_markup() {
        let t = text_extract(
            "<!DOCTYPE html><title>T</title><style>p{}</style><script>if (a<b) x()</script>\
             <p>Fill &amp; rinse<!-- hidden --!>, then <b>drain</b></p><div>Step&nbsp;2</div>\
             <svg><desc>diagram</desc></svg><a href='x>y'>link</a> 1 < 2<!-- never closed",
        );
        assert_eq!(t, "Fill & rinse , then drain\nStep 2\ndiagram link 1 < 2");
        // The three round-3 pathological shapes take linear time here.
        for (what, html) in [
            ("comments", "<!---->x<!-- a -- b -->".repeat(250_000)),
            (
                "formatting",
                format!(
                    "<div>{}</div>{}",
                    "<b id=k>".repeat(505),
                    "<p>x".repeat(99_000)
                ),
            ),
            (
                "attributes",
                format!(
                    "<p {}>x</p>",
                    (0..200_000).map(|i| format!("a{i}=1 ")).collect::<String>()
                ),
            ),
            ("entities", "a&amp;b ".repeat(600_000)),
            (
                "unterminated",
                format!("<p title=\"{}", "x".repeat(5_000_000)),
            ),
        ] {
            let started = std::time::Instant::now();
            let t = text_extract(&html);
            assert!(
                started.elapsed().as_secs() < 3,
                "{what}: {:?}",
                started.elapsed()
            );
            assert!(t.len() <= TEXT_ONLY_MAX_CHARS, "{what}");
        }
    }

    #[test]
    fn text_only_copies_escape_everything() {
        let s = text_only(
            "<title>Boiler</title><p>&lt;script&gt;alert(1)&lt;/script&gt;</p><p>ok</p>",
            &url::Url::parse("https://example.com/p#frag").unwrap(),
            "2026-12-10",
            "it took too long to clean up",
        );
        assert_eq!(s.title.as_deref(), Some("Boiler"));
        assert_eq!(
            s.notice.as_deref(),
            Some("Only the text of this page was saved: it took too long to clean up.")
        );
        assert!(!s.html.contains("<script"), "{}", s.html);
        assert!(
            s.html
                .contains("<p>&lt;script&gt;alert(1)&lt;/script&gt;</p>\n<p>ok</p>")
        );
        assert!(s.html.contains("Content-Security-Policy"));
        assert!(!s.html.contains("#frag"));
        assert_eq!(s.text, "<script>alert(1)</script>\nok");
    }

    #[test]
    fn decoding() {
        assert_eq!(decode(b"caf\xc3\xa9", "text/html; charset=utf-8"), "café");
        assert_eq!(decode(b"caf\xe9", "text/html; charset=ISO-8859-1"), "café");
        assert_eq!(decode(b"caf\xe9", "text/html"), "café");
        assert_eq!(
            decode(b"<meta charset=\"windows-1252\">caf\xe9", "text/html"),
            "<meta charset=\"windows-1252\">café"
        );
        assert_eq!(decode(b"\xef\xbb\xbfhi", "text/html; charset=latin1"), "hi");
        assert_eq!(
            decode_entities("a&#58;b&#x3A;c&colon;d&amp;e&bogus;"),
            "a:b:c:d&e&bogus;"
        );
        assert_eq!(
            decode_entities("a&#0;b&#x0;c&#xD800;d&#1114112;e"),
            "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e"
        );
    }
}
