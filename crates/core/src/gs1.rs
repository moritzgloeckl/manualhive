//! GS1 identifiers for the manual finder: reading the text of a
//! scanned QR code or barcode, and the links a GS1 resolver answers with.
//!
//! [`parse`] accepts
//! - **GS1 Digital Link URIs**, uncompressed
//!   (`https://id.gs1.org/01/09506000134352/10/ABC?17=251231`, any host,
//!   any path prefix, the `gtin` short name too), fully compressed
//!   (`https://id.gs1.org/ARFKk4XBoA`) and partially compressed
//!   (`…/01/09506000134352/<compressed qualifiers>`), decoded by the
//!   GS1 Digital Link compression rules (optimisation table, fixed and
//!   variable numeric, five character encodings, non-GS1 `key=value` pairs).
//!   The EPC binary headers 7A/7B added by the 2025 compression standard
//!   are not supported (reported as an unknown compression code);
//! - **element strings**, bracketed (`(01)09506000134352(10)ABC`) or raw as
//!   a scanner reports a GS1 DataMatrix / GS1-128 (`]d2010950600013435210ABC`
//!   with the group separator after variable-length values);
//! - **bare GTIN-8/12/13/14** (EAN/UPC barcodes), check digit verified.
//!
//! Only product codes (GTIN, AI 01) are looked up; other primary keys (SSCC,
//! GLN, …) are reported as unsupported. [`linkset_links`] turns a resolver's
//! linkset (RFC 9264, `application/linkset+json`) into the manual links in
//! finder order: `gs1:instructions`, then `gs1:quickStartGuide`, then
//! `gs1:pip`.

use serde::Serialize;
use serde_json::Value;
use url::Url;

/// A product code read from a scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gs1Code {
    /// The GTIN as 14 digits (shorter GTINs padded with leading zeros).
    pub gtin: String,
    /// Every GS1 application identifier found, in order (`01` first).
    pub ais: Vec<(String, String)>,
    /// The Digital Link URI that was scanned (`None` for element strings
    /// and bare GTINs).
    pub uri: Option<String>,
}

impl Gs1Code {
    /// The value of an application identifier.
    pub fn ai(&self, ai: &str) -> Option<&str> {
        self.ais
            .iter()
            .find(|(k, _)| k == ai)
            .map(|(_, v)| v.as_str())
    }

    /// The URI to ask for the linkset: the scanned Digital Link itself
    /// (uncompressed: compressed forms are rewritten on the same host and
    /// path prefix, since not every resolver decompresses), else
    /// `{resolver}/01/{gtin}`. The query carries `linkType=linkset` only.
    pub fn linkset_url(&self, resolver: &Url) -> Result<Url, Gs1Error> {
        let mut url = match &self.uri {
            Some(u) => {
                let parsed =
                    Url::parse(u).map_err(|e| Gs1Error::Malformed(format!("bad URI: {e}")))?;
                let (prefix, _) = split_uri(&parsed);
                let mut base = parsed.clone();
                base.set_query(None);
                base.set_fragment(None);
                base.set_path(&format!("{}{}", prefix, self.key_path()));
                base
            }
            None => {
                let mut base = resolver.clone();
                let prefix = base.path().trim_end_matches('/').to_owned();
                base.set_path(&format!("{prefix}{}", self.key_path()));
                base.set_query(None);
                base.set_fragment(None);
                base
            }
        };
        url.set_query(Some("linkType=linkset"));
        Ok(url)
    }

    /// `/01/{gtin}` plus the key qualifiers (`22`, `10`, `21`) in their
    /// Digital Link order.
    fn key_path(&self) -> String {
        let mut p = format!("/01/{}", self.gtin);
        for q in QUALIFIERS {
            if let Some(v) = self.ai(q) {
                p.push('/');
                p.push_str(q);
                p.push('/');
                p.push_str(&percent_encode(v));
            }
        }
        p
    }
}

/// Why a text is not a usable product code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gs1Error {
    /// Not a GS1 code at all.
    NotGs1,
    /// A GTIN whose check digit is wrong (a misread barcode).
    BadCheckDigit,
    /// A GS1 code without a product key (SSCC, GLN, …) or with an
    /// application identifier this reader does not know.
    Unsupported(String),
    /// Looks like GS1 but cannot be read.
    Malformed(String),
}

impl std::fmt::Display for Gs1Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Gs1Error::NotGs1 => f.write_str("this is not a GS1 product code or GS1 Digital Link"),
            Gs1Error::BadCheckDigit => {
                f.write_str("the product number's check digit is wrong (misread barcode?)")
            }
            Gs1Error::Unsupported(m) | Gs1Error::Malformed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Gs1Error {}

/// Key qualifiers of a GTIN, in Digital Link path order.
const QUALIFIERS: [&str; 3] = ["22", "10", "21"];

/// GS1 check digit (mod 10, weights 3/1 from the right) of `body` (the
/// digits without the check digit).
pub fn check_digit(body: &str) -> Option<u8> {
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sum: u32 = body
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 3 } else { 1 })
        .sum();
    Some(((10 - sum % 10) % 10) as u8)
}

/// Whether `digits` is a GTIN-8/12/13/14 with a correct check digit.
pub fn valid_gtin(digits: &str) -> bool {
    matches!(digits.len(), 8 | 12 | 13 | 14)
        && digits.bytes().all(|b| b.is_ascii_digit())
        && check_digit(&digits[..digits.len() - 1])
            == Some(digits.as_bytes()[digits.len() - 1] - b'0')
}

/// A valid GTIN-8/12/13/14 padded to 14 digits (the comparison key of a
/// barcode), `None` for anything else.
pub fn gtin14_key(digits: &str) -> Option<String> {
    gtin14(digits).ok()
}

/// A GTIN padded to 14 digits; `Err` for a wrong check digit or length.
fn gtin14(digits: &str) -> Result<String, Gs1Error> {
    if !matches!(digits.len(), 8 | 12 | 13 | 14) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Gs1Error::Malformed(format!(
            "{digits:?} is not a GTIN (8, 12, 13 or 14 digits)"
        )));
    }
    if !valid_gtin(digits) {
        return Err(Gs1Error::BadCheckDigit);
    }
    Ok(format!("{digits:0>14}"))
}

/// Reads the text of a scanned code (see the module docs).
pub fn parse(text: &str) -> Result<Gs1Code, Gs1Error> {
    let t = text.trim();
    if t.is_empty() {
        return Err(Gs1Error::NotGs1);
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return parse_uri(t);
    }
    if t.starts_with('(') {
        return finish(parse_bracketed(t)?, None);
    }
    let compact: String = t.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    if compact.bytes().all(|b| b.is_ascii_digit()) && matches!(compact.len(), 8 | 12 | 13 | 14) {
        let gtin = gtin14(&compact)?;
        return Ok(Gs1Code {
            ais: vec![("01".into(), gtin.clone())],
            gtin,
            uri: None,
        });
    }
    // A raw element string: symbology identifier, then AIs.
    let raw = ["]C1", "]e0", "]d2", "]Q3", "]J1"]
        .iter()
        .find_map(|p| t.strip_prefix(p))
        .unwrap_or(t);
    if raw.starts_with("01")
        && raw.len() >= 16
        && raw.as_bytes()[2..16].iter().all(u8::is_ascii_digit)
    {
        return finish(parse_raw(raw)?, None);
    }
    Err(Gs1Error::NotGs1)
}

/// Most characters of the AI 10, 21 and 22 values (GS1 General
/// Specifications: X..20 each).
const MAX_QUALIFIER_LEN: usize = 20;

/// GS1 AI encodable character set 82 (the characters allowed in AI 10, 21
/// and 22).
fn is_cset82(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!\"%&'()*+,-./:;<=>?_".contains(c)
}

/// Checks the AI list has a valid GTIN and builds the code: each AI at most
/// once (the same value repeated is tolerated), AI 10/21/22 values of 1–20
/// characters from character set 82.
fn finish(ais: Vec<(String, String)>, uri: Option<String>) -> Result<Gs1Code, Gs1Error> {
    let mut unique: Vec<(String, String)> = Vec::with_capacity(ais.len());
    for (k, v) in ais {
        match unique.iter().find(|(u, _)| *u == k) {
            Some((_, w)) if *w == v => continue,
            Some(_) => {
                return Err(Gs1Error::Malformed(format!(
                    "AI {k} appears twice with different values"
                )));
            }
            None => {}
        }
        if matches!(k.as_str(), "10" | "21" | "22")
            && (v.is_empty() || v.chars().count() > MAX_QUALIFIER_LEN || !v.chars().all(is_cset82))
        {
            return Err(Gs1Error::Malformed(format!(
                "AI {k} must be 1 to {MAX_QUALIFIER_LEN} characters of the GS1 character set"
            )));
        }
        unique.push((k, v));
    }
    let ais = unique;
    let Some((_, gtin)) = ais.iter().find(|(k, _)| k == "01") else {
        let keys: Vec<&str> = ais.iter().map(|(k, _)| k.as_str()).collect();
        return Err(Gs1Error::Unsupported(format!(
            "only product codes (GTIN) can be looked up; this code has {}",
            if keys.is_empty() {
                "no GS1 identifiers".to_owned()
            } else {
                format!("AI {}", keys.join(", "))
            }
        )));
    };
    let gtin = gtin14(gtin)?;
    let mut ais = ais;
    for (k, v) in &mut ais {
        if k == "01" {
            v.clone_from(&gtin);
        }
    }
    // 01 first, the rest in their order.
    ais.sort_by_key(|(k, _)| k != "01");
    Ok(Gs1Code { gtin, ais, uri })
}

// ----------------------------------------------------------- tables --

/// For the first two digits of an AI: its total length (GS1 tableP).
fn ai_length(h1h2: &str) -> Option<usize> {
    Some(match h1h2 {
        "00" | "01" | "02" | "10" | "11" | "12" | "13" | "15" | "16" | "17" | "20" | "21"
        | "22" | "30" | "37" | "90" | "91" | "92" | "93" | "94" | "95" | "96" | "97" | "98"
        | "99" => 2,
        "23" | "24" | "25" | "40" | "41" | "42" | "71" => 3,
        "31" | "32" | "33" | "34" | "35" | "36" | "39" | "43" | "70" | "72" | "80" | "81"
        | "82" => 4,
        _ => return None,
    })
}

/// One component of an AI's value.
#[derive(Debug, Clone, Copy)]
enum Comp {
    /// Fixed-length numeric.
    N(usize),
    /// Variable-length numeric, at most this many digits.
    Nv(usize),
    /// Variable-length alphanumeric, at most this many characters.
    Xv(usize),
}

/// The value format of the AIs this reader knows (a subset of GS1 tableF:
/// product identification, dates, batch/serial, measures and every AI of
/// the optimisation table).
fn ai_format(ai: &str) -> Option<Vec<Comp>> {
    use Comp::{N, Nv, Xv};
    let f = match ai {
        "00" => vec![N(18)],
        "01" | "02" => vec![N(14)],
        "10" | "21" | "22" | "254" | "420" => vec![Xv(20)],
        "11" | "12" | "13" | "15" | "16" | "17" => vec![N(6)],
        "20" => vec![N(2)],
        "235" => vec![N(3), Xv(28)],
        "240" | "241" | "250" | "251" | "400" | "401" | "403" | "90" | "8010" => vec![Xv(30)],
        "253" => vec![N(13), Xv(17)],
        "255" => vec![N(13), Nv(12)],
        "30" | "37" => vec![Nv(8)],
        "402" => vec![N(17)],
        "410" | "411" | "412" | "413" | "414" | "415" | "416" | "417" => vec![N(13)],
        "7003" => vec![N(10)],
        "8011" => vec![Nv(12)],
        "8017" | "8018" => vec![N(18)],
        "8019" => vec![Nv(10)],
        "8200" => vec![Xv(70)],
        "91" | "92" | "93" | "94" | "95" | "96" | "97" | "98" | "99" => vec![Xv(90)],
        _ if ai.len() == 4 && ai.bytes().all(|b| b.is_ascii_digit()) => {
            let n: u32 = ai.parse().ok()?;
            match n {
                3100..=3105
                | 3110..=3115
                | 3120..=3125
                | 3130..=3135
                | 3140..=3145
                | 3150..=3155
                | 3160..=3165
                | 3200..=3375
                | 3400..=3575
                | 3600..=3695
                | 3950..=3959 => {
                    if (3100..=3695).contains(&n) && n % 10 > 5 {
                        return None;
                    }
                    vec![N(6)]
                }
                3900..=3909 | 3920..=3929 => vec![Nv(15)],
                3910..=3919 | 3930..=3939 => vec![N(3), Nv(15)],
                3940..=3943 => vec![N(4)],
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(f)
}

/// GS1 optimisation codes: a two-hex-digit code standing for a sequence of
/// AIs (GS1 tableOpt).
fn optimisation(code: &str) -> Option<&'static [&'static str]> {
    Some(match code {
        "0A" => &["01", "22"],
        "0B" => &["01", "10"],
        "0C" => &["01", "21"],
        "0D" => &["01", "17"],
        "0E" => &["01", "7003"],
        "0F" => &["01", "30"],
        "1A" => &["01", "10", "21", "17"],
        "1B" => &["01", "15"],
        "1C" => &["01", "11"],
        "1D" => &["01", "16"],
        "1E" => &["01", "91"],
        "1F" => &["01", "10", "15"],
        "2A" => &["01", "3100"],
        "2B" => &["01", "3101"],
        "2C" => &["01", "3102"],
        "2D" => &["01", "3103"],
        "2E" => &["01", "3104"],
        "2F" => &["01", "3105"],
        "3A" => &["01", "3200"],
        "3B" => &["01", "3201"],
        "3C" => &["01", "3202"],
        "3D" => &["01", "3203"],
        "3E" => &["01", "3204"],
        "3F" => &["01", "3205"],
        "9A" => &["8010", "8011"],
        "9B" => &["8017", "8019"],
        "9C" => &["8018", "8019"],
        "9D" => &["414", "254"],
        "A0" => &["01", "3920"],
        "A1" => &["01", "3921"],
        "A2" => &["01", "3922"],
        "A3" => &["01", "3923"],
        "A4" => &["01", "3924"],
        "A5" => &["01", "3925"],
        "A6" => &["01", "3926"],
        "A7" => &["01", "3927"],
        "A8" => &["01", "3928"],
        "A9" => &["01", "3929"],
        "C0" => &["255", "3900"],
        "C1" => &["255", "3901"],
        "C2" => &["255", "3902"],
        "C3" => &["255", "3903"],
        "C4" => &["255", "3904"],
        "C5" => &["255", "3905"],
        "C6" => &["255", "3906"],
        "C7" => &["255", "3907"],
        "C8" => &["255", "3908"],
        "C9" => &["255", "3909"],
        "CA" => &["255", "3940"],
        "CB" => &["255", "3941"],
        "CC" => &["255", "3942"],
        "CD" => &["255", "3943"],
        _ => return None,
    })
}

/// Digital Link short names of AIs (path and query keys).
fn short_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "gtin" => "01",
        "cpv" => "22",
        "lot" => "10",
        "ser" => "21",
        "exp" => "17",
        "expdt" => "7003",
        "bestbefore" | "bbd" => "15",
        _ => return None,
    })
}

fn is_ai(s: &str) -> bool {
    (2..=4).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_digit())
        && ai_length(&s[..2]) == Some(s.len())
}

// -------------------------------------------------- element strings --

fn unknown_ai(ai: &str) -> Gs1Error {
    Gs1Error::Unsupported(format!("unknown GS1 application identifier {ai}"))
}

/// `(01)09506000134352(10)ABC`.
fn parse_bracketed(t: &str) -> Result<Vec<(String, String)>, Gs1Error> {
    let mut out = Vec::new();
    let mut rest = t;
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('(') else {
            return Err(Gs1Error::Malformed("expected '(' before an AI".into()));
        };
        let Some((ai, tail)) = after.split_once(')') else {
            return Err(Gs1Error::Malformed(
                "unclosed '(' in the element string".into(),
            ));
        };
        if !is_ai(ai) {
            return Err(unknown_ai(ai));
        }
        let end = tail.find('(').unwrap_or(tail.len());
        out.push((ai.to_owned(), tail[..end].to_owned()));
        rest = &tail[end..];
    }
    Ok(out)
}

/// A raw element string: fixed-length values run into the next AI,
/// variable-length ones end at the group separator (or the end).
fn parse_raw(t: &str) -> Result<Vec<(String, String)>, Gs1Error> {
    const GS: char = '\u{1d}';
    let mut out = Vec::new();
    let mut rest = t.trim_start_matches(GS);
    while !rest.is_empty() {
        let Some(len) = rest.get(..2).and_then(ai_length) else {
            return Err(Gs1Error::Malformed("cannot read the element string".into()));
        };
        let Some(ai) = rest.get(..len) else {
            return Err(Gs1Error::Malformed("the element string ends early".into()));
        };
        let format = ai_format(ai).ok_or_else(|| unknown_ai(ai))?;
        rest = &rest[len..];
        let fixed: Option<usize> = format.iter().try_fold(0usize, |acc, c| match c {
            Comp::N(n) => Some(acc + n),
            _ => None,
        });
        let value = match fixed {
            Some(n) => {
                let Some(v) = rest.get(..n) else {
                    return Err(Gs1Error::Malformed(format!("AI {ai} is too short")));
                };
                rest = &rest[n..];
                v
            }
            None => {
                let end = rest.find(GS).unwrap_or(rest.len());
                let v = &rest[..end];
                rest = &rest[end..];
                v
            }
        };
        out.push((ai.to_owned(), value.to_owned()));
        rest = rest.trim_start_matches(GS);
    }
    Ok(out)
}

// ---------------------------------------------------- Digital Link --

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path prefix before the GS1 part and the GS1 segments.
fn split_uri(url: &Url) -> (String, Vec<String>) {
    let segs: Vec<String> = url
        .path_segments()
        .map(|s| s.map(str::to_owned).collect())
        .unwrap_or_default();
    // The primary key: `01`/`gtin` followed by a value, or else the last
    // segment (compressed).
    const PRIMARY: [&str; 15] = [
        "01", "gtin", "00", "253", "255", "401", "402", "414", "417", "8003", "8004", "8006",
        "8010", "8013", "8017",
    ];
    let start = segs
        .iter()
        .enumerate()
        .position(|(i, s)| PRIMARY.contains(&s.as_str()) && i + 1 < segs.len())
        .or_else(|| (!segs.is_empty()).then(|| segs.len() - 1))
        .unwrap_or(0);
    let prefix: String = segs[..start]
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{s}"))
        .collect();
    (prefix, segs[start..].to_vec())
}

fn is_base64_segment(s: &str) -> bool {
    s.len() >= 4
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn parse_uri(t: &str) -> Result<Gs1Code, Gs1Error> {
    let url = Url::parse(t).map_err(|_| Gs1Error::NotGs1)?;
    let (_, segs) = split_uri(&url);
    let segs: Vec<String> = segs.into_iter().filter(|s| !s.is_empty()).collect();
    let mut ais: Vec<(String, String)> = Vec::new();
    match segs.first().map(String::as_str) {
        Some("01" | "gtin") => {
            let mut i = 0;
            while i < segs.len() {
                let key = short_name(&segs[i]).unwrap_or(&segs[i]).to_owned();
                if is_ai(&key) && i + 1 < segs.len() {
                    ais.push((key, percent_decode(&segs[i + 1])));
                    i += 2;
                } else if i + 1 == segs.len() && is_base64_segment(&segs[i]) {
                    // Partially compressed: the qualifiers are compressed.
                    ais.extend(decompress(&segs[i])?);
                    i += 1;
                } else {
                    return Err(Gs1Error::Malformed(format!(
                        "unexpected path segment {:?} in the Digital Link",
                        segs[i]
                    )));
                }
            }
        }
        Some(last) if segs.len() == 1 && is_base64_segment(last) => {
            ais = decompress(last).map_err(|e| match e {
                // A random short path is not a compressed link.
                Gs1Error::Malformed(_) | Gs1Error::Unsupported(_) => Gs1Error::NotGs1,
                other => other,
            })?;
            if !ais.iter().any(|(k, _)| k == "01") {
                return Err(Gs1Error::NotGs1);
            }
        }
        _ => {
            // Another primary key (00, 414, …) or not GS1 at all.
            return match segs.first() {
                Some(k) if is_ai(k) && segs.len() >= 2 => Err(Gs1Error::Unsupported(format!(
                    "only product codes (GTIN) can be looked up; this link is for AI {k}"
                ))),
                _ => Err(Gs1Error::NotGs1),
            };
        }
    }
    // Data attributes in the query (`17=251231`, `exp=…`).
    for (k, v) in url.query_pairs() {
        let key = short_name(&k)
            .map(str::to_owned)
            .unwrap_or_else(|| k.to_string());
        if is_ai(&key) {
            ais.push((key, v.to_string()));
        }
    }
    let mut clean = url.clone();
    clean.set_fragment(None);
    finish(ais, Some(clean.to_string()))
}

// ------------------------------------------------------ compression --

const SAFE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

struct Bits {
    bits: Vec<bool>,
    pos: usize,
}

impl Bits {
    fn from_base64(s: &str) -> Option<Bits> {
        let mut bits = Vec::with_capacity(s.len() * 6);
        for b in s.bytes() {
            let v = SAFE64.iter().position(|c| *c == b)?;
            for i in (0..6).rev() {
                bits.push((v >> i) & 1 == 1);
            }
        }
        Some(Bits { bits, pos: 0 })
    }

    fn remaining(&self) -> usize {
        self.bits.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&[bool], Gs1Error> {
        if self.remaining() < n {
            return Err(Gs1Error::Malformed("the compressed link ends early".into()));
        }
        let s = &self.bits[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn uint(&mut self, n: usize) -> Result<u64, Gs1Error> {
        if n > 64 {
            return Err(Gs1Error::Malformed("value too long".into()));
        }
        Ok(self
            .take(n)?
            .iter()
            .fold(0u64, |acc, b| (acc << 1) | u64::from(*b)))
    }

    /// `n` bits as a decimal number of any size.
    fn decimal(&mut self, n: usize) -> Result<String, Gs1Error> {
        let bits = self.take(n)?.to_vec();
        // Little-endian base-10 digits, doubled per bit.
        let mut digits: Vec<u8> = vec![0];
        for b in bits {
            let mut carry = u8::from(b);
            for d in &mut digits {
                let v = *d * 2 + carry;
                *d = v % 10;
                carry = v / 10;
            }
            if carry > 0 {
                digits.push(carry);
            }
        }
        Ok(digits.iter().rev().map(|d| (b'0' + d) as char).collect())
    }
}

/// Bits used for a numeric value of `digits` digits.
fn value_bits(digits: usize) -> usize {
    (digits as f64 * 10f64.log2() + 0.01).ceil() as usize
}

/// Bits used for the length of a value of at most `max` characters.
fn length_bits(max: usize) -> usize {
    ((max as f64).log2() + 0.01).ceil() as usize
}

fn read_chars(bits: &mut Bits, enc: u64, n: usize) -> Result<String, Gs1Error> {
    const HEX: &[u8] = b"0123456789ABCDEF";
    Ok(match enc {
        0 => {
            if n == 0 {
                String::new()
            } else {
                format!("{:0>n$}", bits.decimal(value_bits(n))?)
            }
        }
        1 | 2 => {
            let mut s = String::with_capacity(n);
            for _ in 0..n {
                let c = HEX[bits.uint(4)? as usize] as char;
                s.push(if enc == 1 { c.to_ascii_lowercase() } else { c });
            }
            s
        }
        3 => {
            let mut s = String::with_capacity(n);
            for _ in 0..n {
                s.push(SAFE64[bits.uint(6)? as usize] as char);
            }
            s
        }
        4 => {
            let mut s = String::with_capacity(n);
            for _ in 0..n {
                s.push(bits.uint(7)? as u8 as char);
            }
            s
        }
        _ => {
            return Err(Gs1Error::Malformed(format!(
                "unknown character encoding {enc}"
            )));
        }
    })
}

fn read_value(bits: &mut Bits, ai: &str) -> Result<String, Gs1Error> {
    let format = ai_format(ai).ok_or_else(|| unknown_ai(ai))?;
    let mut value = String::new();
    for c in format {
        match c {
            Comp::N(n) => {
                let v = bits.decimal(value_bits(n))?;
                if v.len() > n {
                    return Err(Gs1Error::Malformed(format!("AI {ai} value too long")));
                }
                value.push_str(&format!("{v:0>n$}"));
            }
            Comp::Nv(m) => {
                let len = bits.uint(length_bits(m))? as usize;
                if len > 0 {
                    value.push_str(&bits.decimal(value_bits(len))?);
                }
            }
            Comp::Xv(m) => {
                let enc = bits.uint(3)?;
                let len = bits.uint(length_bits(m))? as usize;
                value.push_str(&read_chars(bits, enc, len)?);
            }
        }
    }
    Ok(value)
}

/// Decodes a compressed Digital Link segment into its AIs (non-GS1
/// `key=value` pairs are read and dropped).
pub fn decompress(segment: &str) -> Result<Vec<(String, String)>, Gs1Error> {
    let mut bits = Bits::from_base64(segment)
        .ok_or_else(|| Gs1Error::Malformed("not a compressed Digital Link".into()))?;
    let mut out = Vec::new();
    let nibble = |b: &mut Bits| b.uint(4).map(|v| v as u8);
    while bits.remaining() > 8 {
        let (h1, h2) = (nibble(&mut bits)?, nibble(&mut bits)?);
        if h1 <= 9 && h2 <= 9 {
            let h1h2 = format!("{h1}{h2}");
            let len = ai_length(&h1h2).ok_or_else(|| {
                Gs1Error::Unsupported(format!("unknown GS1 application identifier {h1h2}…"))
            })?;
            let mut ai = h1h2;
            for _ in 2..len {
                let d = nibble(&mut bits)?;
                if d > 9 {
                    return Err(Gs1Error::Malformed("AI digits must be numeric".into()));
                }
                ai.push((b'0' + d) as char);
            }
            let v = read_value(&mut bits, &ai)?;
            out.push((ai, v));
        } else if let Some(seq) = optimisation(&format!("{h1:X}{h2:X}")) {
            for ai in seq {
                let v = read_value(&mut bits, ai)?;
                out.push(((*ai).to_owned(), v));
            }
        } else if h1 == 0xF {
            // Non-GS1 key=value: 7-bit key length (h2 holds its first 4
            // bits), 6-bit key characters, then an encoded value.
            let key_len = (usize::from(h2) << 3) | bits.uint(3)? as usize;
            let _key = read_chars(&mut bits, 3, key_len)?;
            let enc = bits.uint(3)?;
            let len = bits.uint(7)? as usize;
            let _value = read_chars(&mut bits, enc, len)?;
        } else {
            return Err(Gs1Error::Malformed(format!(
                "unknown compression code {h1:X}{h2:X}"
            )));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ linkset --

/// The kinds of link the finder offers, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkKind {
    /// `gs1:instructions`: the instructions for use.
    Instructions,
    /// `gs1:quickStartGuide`.
    QuickStartGuide,
    /// `gs1:pip`: the product information page.
    Pip,
}

impl LinkKind {
    fn from_relation(rel: &str) -> Option<LinkKind> {
        // `gs1:` is https://ref.gs1.org/voc/ (GS1 Web Vocabulary); older
        // resolvers answer with gs1.org/voc/.
        let name = rel
            .strip_prefix("https://ref.gs1.org/voc/")
            .or_else(|| rel.strip_prefix("http://ref.gs1.org/voc/"))
            .or_else(|| rel.strip_prefix("https://gs1.org/voc/"))
            .or_else(|| rel.strip_prefix("http://gs1.org/voc/"))
            .or_else(|| rel.strip_prefix("https://www.gs1.org/voc/"))
            .or_else(|| rel.strip_prefix("gs1:"))?;
        match name {
            "instructions" => Some(LinkKind::Instructions),
            "quickStartGuide" => Some(LinkKind::QuickStartGuide),
            "pip" => Some(LinkKind::Pip),
            _ => None,
        }
    }

    /// The link type name (`gs1:instructions`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Instructions => "gs1:instructions",
            LinkKind::QuickStartGuide => "gs1:quickStartGuide",
            LinkKind::Pip => "gs1:pip",
        }
    }
}

/// One manual link from a linkset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinksetLink {
    pub kind: LinkKind,
    /// Absolute http(s) URL.
    pub href: String,
    pub title: Option<String>,
    /// The media type the resolver announces (`application/pdf`, …).
    pub content_type: Option<String>,
    pub languages: Vec<String>,
}

/// The manual links of a linkset document: instructions first, then quick
/// start guides, then product information pages; within a kind in the
/// resolver's order; each URL once. Relative targets are resolved against
/// the context's `anchor` (else `base`). `Err` when the document is not a
/// linkset.
pub fn linkset_links(doc: &Value, base: &Url) -> Result<Vec<LinksetLink>, String> {
    let contexts = doc
        .get("linkset")
        .and_then(Value::as_array)
        .ok_or("the answer is not a linkset (no \"linkset\" array)")?;
    let mut out: Vec<LinksetLink> = Vec::new();
    for ctx in contexts {
        let Some(obj) = ctx.as_object() else {
            continue;
        };
        let anchor = obj
            .get("anchor")
            .and_then(Value::as_str)
            .and_then(|a| base.join(a).ok())
            .unwrap_or_else(|| base.clone());
        for (rel, targets) in obj {
            let Some(kind) = LinkKind::from_relation(rel) else {
                continue;
            };
            let targets: Vec<&Value> = match targets {
                Value::Array(a) => a.iter().collect(),
                Value::Object(_) => vec![targets],
                _ => continue,
            };
            for t in targets {
                let Some(href) = t.get("href").and_then(Value::as_str) else {
                    continue;
                };
                let Ok(url) = anchor.join(href) else {
                    continue;
                };
                if !matches!(url.scheme(), "http" | "https") {
                    continue;
                }
                let title = match t.get("title") {
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => t
                        .get("title*")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|v| v.get("value"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }
                .map(|s| s.chars().take(300).collect::<String>())
                .filter(|s| !s.trim().is_empty());
                let languages = match t.get("hreflang") {
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                    Some(Value::String(s)) => vec![s.clone()],
                    _ => Vec::new(),
                };
                out.push(LinksetLink {
                    kind,
                    href: url.to_string(),
                    title,
                    content_type: t.get("type").and_then(Value::as_str).map(str::to_owned),
                    languages,
                });
            }
        }
    }
    out.sort_by_key(|l| l.kind);
    let mut seen = std::collections::HashSet::new();
    out.retain(|l| seen.insert(l.href.clone()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn check_digits() {
        assert_eq!(check_digit("0950600013435"), Some(2));
        assert!(valid_gtin("09506000134352"));
        assert!(valid_gtin("9506000134352")); // GTIN-13
        assert!(valid_gtin("96385074")); // GTIN-8
        assert!(valid_gtin("036000291452")); // UPC-A
        assert!(!valid_gtin("09506000134353"));
        assert!(!valid_gtin("0950600013435"));
        assert_eq!(check_digit(""), None);
        assert_eq!(check_digit("12a"), None);
    }

    #[test]
    fn uncompressed_digital_link() {
        let c = parse("https://id.gs1.org/01/09506000134352/10/ABC").unwrap();
        assert_eq!(c.gtin, "09506000134352");
        assert_eq!(c.ai("10"), Some("ABC"));
        assert_eq!(
            c.uri.as_deref(),
            Some("https://id.gs1.org/01/09506000134352/10/ABC")
        );
        let r = Url::parse("https://resolver.example").unwrap();
        assert_eq!(
            c.linkset_url(&r).unwrap().as_str(),
            "https://id.gs1.org/01/09506000134352/10/ABC?linkType=linkset"
        );

        // Any host, a path prefix, short names, query attributes,
        // percent-encoding; a GTIN-13 is padded.
        let c = parse("https://brand.example/dl/gtin/9506000134352/lot/A%2FB?17=251231&utm=x#top")
            .unwrap();
        assert_eq!(c.gtin, "09506000134352");
        assert_eq!(c.ai("10"), Some("A/B"));
        assert_eq!(c.ai("17"), Some("251231"));
        assert_eq!(
            c.linkset_url(&r).unwrap().as_str(),
            "https://brand.example/dl/01/09506000134352/10/A%2FB?linkType=linkset"
        );

        assert_eq!(
            parse("https://id.gs1.org/01/09506000134353"),
            Err(Gs1Error::BadCheckDigit)
        );
        assert!(matches!(
            parse("https://id.gs1.org/414/9520123456788"),
            Err(Gs1Error::Unsupported(_))
        ));
        assert_eq!(parse("https://example.com/about/us"), Err(Gs1Error::NotGs1));
        assert_eq!(parse("https://example.com/"), Err(Gs1Error::NotGs1));
        assert!(matches!(
            parse("https://id.gs1.org/01/09506000134352/zz/1/2"),
            Err(Gs1Error::Malformed(_))
        ));
    }

    /// Vectors encoded by hand following the GS1 Digital Link compression
    /// rules (optimisation code 0B = 01+10; 47 bits for 14 digits; "ABC"
    /// as upper-case hex).
    #[test]
    fn compressed_digital_link() {
        let c = parse("https://id.gs1.org/ARFKk4XBoA").unwrap();
        assert_eq!(c.gtin, "09506000134352");
        assert_eq!(c.ais.len(), 1);
        let r = Url::parse("https://id.gs1.org").unwrap();
        assert_eq!(
            c.linkset_url(&r).unwrap().as_str(),
            "https://id.gs1.org/01/09506000134352?linkType=linkset"
        );

        let opt = parse("https://id.gs1.org/CxFKk4XBoIdXg").unwrap();
        let plain = parse("https://id.gs1.org/ARFKk4XBoCCHV4").unwrap();
        for c in [&opt, &plain] {
            assert_eq!(c.gtin, "09506000134352");
            assert_eq!(c.ai("10"), Some("ABC"));
        }
        let c = parse("https://example.org/p/DBFKk4XBoAowOQ").unwrap();
        assert_eq!(c.ai("21"), Some("12345"));
        assert_eq!(
            c.linkset_url(&r).unwrap().as_str(),
            "https://example.org/p/01/09506000134352/21/12345?linkType=linkset"
        );

        // Partially compressed: key in the clear, qualifiers compressed
        // (AI 10 "ABC" alone: 0001 0000 + 010 + 00011 + 3 × 4 bits).
        let c = parse("https://id.gs1.org/01/09506000134352/EEOrw").unwrap();
        assert_eq!(c.ai("10"), Some("ABC"));

        // From the GS1 compression prototype's examples (hand-decoded:
        // optimisation 0C = 01 + 21, serial "43786").
        let c = parse("https://dlnkd.tn.gg/DBHKVAdpQgqrCg").unwrap();
        assert_eq!(c.gtin, "09780345418913");
        assert_eq!(c.ai("21"), Some("43786"));
        assert_eq!(
            c.linkset_url(&r).unwrap().as_str(),
            "https://dlnkd.tn.gg/01/09780345418913/21/43786?linkType=linkset"
        );

        // A short random path is not a compressed link.
        assert_eq!(parse("https://example.com/Contact"), Err(Gs1Error::NotGs1));
    }

    #[test]
    fn element_strings_and_bare_gtins() {
        let c = parse("(01)09506000134352(10)ABC(17)251231").unwrap();
        assert_eq!(c.ai("10"), Some("ABC"));
        assert_eq!(c.ai("17"), Some("251231"));
        assert_eq!(c.uri, None);
        let c = parse("]d2010950600013435210ABC\u{1d}17251231").unwrap();
        assert_eq!(c.ai("10"), Some("ABC"));
        assert_eq!(c.ai("17"), Some("251231"));
        let c = parse("0109506000134352172512311012").unwrap();
        assert_eq!(c.ai("17"), Some("251231"));
        assert_eq!(c.ai("10"), Some("12"));

        for bare in [
            "9506000134352",
            "09506000134352",
            "96385074",
            "036000291452",
            "4 006381 333931",
        ] {
            let c = parse(bare).unwrap_or_else(|e| panic!("{bare}: {e}"));
            assert_eq!(c.gtin.len(), 14, "{bare}");
        }
        assert_eq!(parse("9506000134353"), Err(Gs1Error::BadCheckDigit));
        assert_eq!(parse("12345"), Err(Gs1Error::NotGs1));
        assert_eq!(parse("hello"), Err(Gs1Error::NotGs1));
        assert_eq!(parse(""), Err(Gs1Error::NotGs1));
        assert!(matches!(
            parse("(00)106141412345678908"),
            Err(Gs1Error::Unsupported(_))
        ));
        assert!(matches!(parse("(01"), Err(Gs1Error::Malformed(_))));

        // AI 10/21/22: 1–20 characters of character set 82.
        let ok = "A".repeat(20);
        assert!(parse(&format!("(01)09506000134352(21){ok}")).is_ok());
        for bad in [
            format!("(01)09506000134352(21){ok}X"),
            "(01)09506000134352(10)AB C".to_owned(),
            "(01)09506000134352(22)Ä1".to_owned(),
            "https://id.gs1.org/01/09506000134352/10/A%20B".to_owned(),
            format!("https://id.gs1.org/01/09506000134352/21/{}", "9".repeat(21)),
        ] {
            assert!(
                matches!(parse(&bad), Err(Gs1Error::Malformed(_))),
                "{bad}: {:?}",
                parse(&bad)
            );
        }
        // A second, different GTIN is an error; the same one twice is not.
        assert!(matches!(
            parse("(01)09506000134352(01)04006381333931"),
            Err(Gs1Error::Malformed(_))
        ));
        assert!(parse("(01)09506000134352(01)09506000134352").is_ok());
        assert!(matches!(
            parse("https://id.gs1.org/01/09506000134352?01=04006381333931"),
            Err(Gs1Error::Malformed(_))
        ));
    }

    #[test]
    fn linksets_in_finder_order() {
        let doc = json!({
            "linkset": [{
                "anchor": "https://id.gs1.org/01/09506000134352",
                "https://gs1.org/voc/pip": [{"href": "https://brand.example/p/1", "title": "Product page"}],
                "https://gs1.org/voc/quickStartGuide": [{"href": "/qs.pdf", "type": "application/pdf"}],
                "https://gs1.org/voc/instructions": [
                    {"href": "https://brand.example/manual-en.pdf", "type": "application/pdf",
                     "hreflang": ["en"], "title": "Instructions"},
                    {"href": "https://brand.example/manual-de.pdf", "hreflang": "de",
                     "title*": [{"value": "Anleitung", "language": "de"}]}
                ],
                "https://gs1.org/voc/defaultLink": [{"href": "https://brand.example/"}],
                "gs1:pip": {"href": "https://brand.example/manual-en.pdf"}
            }]
        });
        // Current resolvers use the ref.gs1.org vocabulary IRIs.
        let current = json!({"linkset": [{
            "https://ref.gs1.org/voc/pip": [{"href": "https://brand.example/p/2"}],
            "http://ref.gs1.org/voc/instructions": [{"href": "https://brand.example/m.pdf"}]
        }]});
        let base0 = Url::parse("https://id.gs1.org/01/09506000134352").unwrap();
        let links = linkset_links(&current, &base0).unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].kind, LinkKind::Instructions);
        assert_eq!(links[1].kind, LinkKind::Pip);
        assert_eq!(links[1].href, "https://brand.example/p/2");
        let base = Url::parse("https://id.gs1.org/01/09506000134352?linkType=linkset").unwrap();
        let links = linkset_links(&doc, &base).unwrap();
        let kinds: Vec<LinkKind> = links.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            [
                LinkKind::Instructions,
                LinkKind::Instructions,
                LinkKind::QuickStartGuide,
                LinkKind::Pip
            ]
        );
        assert_eq!(links[0].title.as_deref(), Some("Instructions"));
        assert_eq!(links[0].languages, ["en"]);
        assert_eq!(links[1].title.as_deref(), Some("Anleitung"));
        assert_eq!(links[2].href, "https://id.gs1.org/qs.pdf");
        assert_eq!(links[2].content_type.as_deref(), Some("application/pdf"));
        assert_eq!(links[3].href, "https://brand.example/p/1");

        assert!(linkset_links(&json!({"links": []}), &base).is_err());
        assert!(linkset_links(&json!([1, 2]), &base).is_err());
        // Malformed entries are skipped, not fatal.
        let odd = json!({"linkset": [7, {"https://gs1.org/voc/instructions": [
            {"title": "no href"}, {"href": "javascript:alert(1)"}, {"href": 5},
            {"href": "https://ok.example/m.pdf"}]}]});
        let links = linkset_links(&odd, &base).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].href, "https://ok.example/m.pdf");
    }
}
