//! Nameplate (rating plate) parsing: brand, model, serial and production
//! date from the OCR text of a photo of an appliance's type plate.
//!
//! Pure rules, no AI and no network:
//! - **Brand**: the Inbox brand rules ([`crate::suggest`]: built-in list
//!   plus the household's brands and aliases).
//! - **Model**: the value after a label, by priority: `E-Nr.` (BSH),
//!   `Model`/`Model No.`/`Model Code`/`Mod.`/`Modell`, `REF`, then
//!   `Type`/`Typ`. A short letter prefix printed apart from its digits is
//!   one model (`KB 4310`, `G 7100 SC`). Without a label, the Inbox model
//!   rules (a model-number shape next to the brand) are the fallback.
//! - **Serial**: the value after `S/N`, `SN`, `Serial No.`, `Ser.-Nr.`,
//!   `Seriennummer`, `N° de série`, `Serial/Série`, then BSH's `Z-Nr.`,
//!   then Miele's bare `Nr.`; without any of those, the BSH `FD` code.
//!   Dots between digits are kept (`12.345.678.9`). Material and article
//!   numbers (`Mat.-Nr.`, `Art.-Nr.`, `PNC`) are skipped.
//! - **Production date** (`YYYY-MM`): the BSH `FD` code where decodable
//!   ([`decode_bsh_fd`]), a value after `Mfg date`/`Manufactured`/
//!   `Herstelldatum`/…, else a free-standing `MM/YYYY`.
//! - Power ratings (`230 V`, `50 Hz`, `2000 W`) are never models or serials.
//!
//! Labels are matched on a key without case, diacritics and separators, so
//! `E-Nr.`, `E-NR:` and `ENr` are one label and OCR spacing (`S / N`) does
//! not matter. A label at the end of a line takes the first word of the next
//! line as its value (plates that print the label above the value).

use serde::Serialize;

use crate::normalize::{fold_char, normalize_model};
use crate::suggest::{SuggestInput, looks_like_model, suggest};

/// What was read from a nameplate. Every field may be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Nameplate {
    /// Brand display name (from the brand list), e.g. `Bosch`.
    pub brand: Option<String>,
    /// Model as printed, e.g. `SMV4HCX48E/01`.
    pub model: Option<String>,
    pub serial: Option<String>,
    /// `YYYY-MM`.
    pub production_date: Option<String>,
    /// The BSH `FD` code as printed (4 digits).
    pub fd: Option<String>,
    /// English device type label (`Dishwasher`, …) when the plate names it.
    pub device_type: Option<String>,
    /// Whether the model came after a label (more reliable than the
    /// fallback), used to rank OCR attempts.
    #[serde(skip)]
    pub model_from_label: bool,
}

impl Nameplate {
    /// How much was found (ranks OCR runs in different rotations).
    pub fn score(&self) -> u32 {
        let mut s = 0;
        if self.brand.is_some() {
            s += 3;
        }
        if self.model.is_some() {
            s += if self.model_from_label { 3 } else { 1 };
        }
        if self.serial.is_some() {
            s += 2;
        }
        if self.production_date.is_some() {
            s += 1;
        }
        s
    }

    /// A device name from what was read: "Bosch Dishwasher", "Bosch
    /// SMV4HCX48E", "Dishwasher" or the model; `None` when nothing was read.
    pub fn suggested_name(&self) -> Option<String> {
        let what = self.device_type.as_deref().or(self
            .model
            .as_deref()
            .map(|m| m.split('/').next().unwrap_or(m)));
        match (self.brand.as_deref(), what) {
            (Some(b), Some(w)) => Some(format!("{b} {w}")),
            (Some(b), None) => Some(b.to_owned()),
            (None, Some(w)) => Some(w.to_owned()),
            (None, None) => None,
        }
    }

    /// Whether brand, a labelled model and a serial were all found (no
    /// other rotation needs to be tried).
    pub fn is_complete(&self) -> bool {
        self.brand.is_some()
            && self.model.is_some()
            && self.model_from_label
            && self.serial.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// Model label with its priority (lower wins).
    Model(u8),
    /// Serial label with its priority (lower wins).
    Serial(u8),
    Fd,
    Date,
    /// Electrolux/AEG product number code ("PNC 911 539 123"): a model
    /// key made of digit groups, used only without a model label.
    Pnc,
    /// A label whose value is never wanted (material or article numbers):
    /// consumed so its words are not read as another label's value.
    Ignore,
}

/// Label keys (see [`label_key`]) and what they introduce.
const LABELS: &[(&str, Field)] = &[
    ("enr", Field::Model(0)),
    ("eno", Field::Model(0)),
    ("model", Field::Model(1)),
    ("modelno", Field::Model(1)),
    ("modelnr", Field::Model(1)),
    ("modelnumber", Field::Model(1)),
    ("modelcode", Field::Model(1)),
    ("modelname", Field::Model(1)),
    ("modell", Field::Model(1)),
    ("modellnr", Field::Model(1)),
    ("modellnummer", Field::Model(1)),
    ("modele", Field::Model(1)),
    ("modelo", Field::Model(1)),
    ("modello", Field::Model(1)),
    ("mod", Field::Model(1)),
    ("ref", Field::Model(2)),
    ("reference", Field::Model(2)),
    ("type", Field::Model(3)),
    ("typ", Field::Model(3)),
    ("typenr", Field::Model(3)),
    ("typnr", Field::Model(3)),
    ("sn", Field::Serial(0)),
    ("serial", Field::Serial(0)),
    ("serialno", Field::Serial(0)),
    ("serialnr", Field::Serial(0)),
    ("serialnumber", Field::Serial(0)),
    ("serno", Field::Serial(0)),
    ("sernr", Field::Serial(0)),
    ("seriennummer", Field::Serial(0)),
    ("seriennr", Field::Serial(0)),
    ("ndeserie", Field::Serial(0)),
    ("nodeserie", Field::Serial(0)),
    ("numerodeserie", Field::Serial(0)),
    ("serialserie", Field::Serial(0)),
    ("snnserie", Field::Serial(0)),
    ("serialnoserie", Field::Serial(0)),
    ("znr", Field::Serial(1)),
    // Miele prints the serial after a bare "Nr.".
    ("nr", Field::Serial(2)),
    ("matnr", Field::Ignore),
    ("materialnr", Field::Ignore),
    ("materialnummer", Field::Ignore),
    ("artnr", Field::Ignore),
    ("artikelnr", Field::Ignore),
    ("pnc", Field::Pnc),
    ("fd", Field::Fd),
    ("mfgdate", Field::Date),
    ("mfg", Field::Date),
    ("mfd", Field::Date),
    ("manufactured", Field::Date),
    ("manufacturedate", Field::Date),
    ("dateofmanufacture", Field::Date),
    ("productiondate", Field::Date),
    ("proddate", Field::Date),
    ("herstelldatum", Field::Date),
    ("produktionsdatum", Field::Date),
    ("datedefabrication", Field::Date),
];

/// Words that may sit between a label and its value (`Model No. : X`).
const FILLERS: &[&str] = &["", "no", "nr", "n", "number", "nummer", "num", "code"];

/// A label key: folded to lowercase ASCII with only letters and digits.
fn label_key(s: &str) -> String {
    let mut folded = String::with_capacity(s.len());
    for c in s.chars() {
        fold_char(c, &mut folded);
    }
    folded.retain(|c| c.is_ascii_alphanumeric());
    folded
}

/// A line split into words. `:` separates (`S/N:123` → `S/N`, `123`).
fn line_tokens(line: &str) -> Vec<String> {
    line.replace([':', '|', ';'], " ")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Trims punctuation a value does not end or start with.
fn clean_value(raw: &str) -> &str {
    raw.trim_matches(|c: char| matches!(c, '.' | ',' | '\'' | '"' | '(' | ')' | '[' | ']' | '*'))
}

/// The label starting at `toks[i]` (1–3 words, longest first): its field
/// and the number of words it takes.
fn label_at(toks: &[String], i: usize) -> Option<(Field, usize)> {
    for n in (1..=3).rev() {
        if i + n > toks.len() {
            continue;
        }
        let key = label_key(&toks[i..i + n].concat());
        if key.is_empty() {
            continue;
        }
        if let Some((_, f)) = LABELS.iter().find(|(k, _)| *k == key) {
            return Some((*f, n));
        }
    }
    None
}

fn is_serial(v: &str) -> bool {
    let digits = v.chars().filter(char::is_ascii_digit).count();
    // Dots only between digits ("12.345.678.9").
    let b = v.as_bytes();
    let dots_ok = b.iter().enumerate().all(|(i, c)| {
        *c != b'.'
            || (i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit())
    });
    (4..=30).contains(&v.len())
        && digits >= 2
        && dots_ok
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | '.'))
        && looks_like_power(v).is_none()
}

/// A model printed with spaces: a 1–3 letter prefix followed by a part
/// starting with a digit (Liebherr "KB 4310", Miele "G 7100 SC", Bosch
/// E-Nr. "KG 39 NXI 4A"), plus up to three short capital suffixes ("SC",
/// "NXI", "4A"). `None` when `vals` does not start like that.
fn spaced_model(vals: &[&str]) -> Option<String> {
    let first = clean_value(vals.first()?);
    let second = clean_value(vals.get(1)?);
    let short_letters =
        |t: &str| (1..=3).contains(&t.len()) && t.chars().all(|c| c.is_ascii_uppercase());
    if !short_letters(first)
        || !second.starts_with(|c: char| c.is_ascii_digit())
        || looks_like_power(second).is_some()
    {
        return None;
    }
    let suffix = |t: &str| {
        short_letters(t)
            || ((1..=3).contains(&t.len())
                && t.chars().any(|c| c.is_ascii_uppercase())
                && t.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    };
    let mut parts = vec![first, second];
    for t in vals.iter().skip(2).take(3) {
        let t = clean_value(t);
        // "4A" reads like 4 ampere right after the number, but is a model
        // group after a letter group ("KG 39 NXI 4A").
        let power = looks_like_power(t).is_some() && parts.len() < 3;
        if suffix(t) && !power && label_at(&[t.to_owned()], 0).is_none() {
            parts.push(t);
        } else {
            break;
        }
    }
    let joined = parts.join(" ");
    looks_like_model(&joined.replace(' ', ""), true).map(|_| joined)
}

/// A product number code of 2–4 digit groups ("911 539 123", or written
/// together "911539123"), 8 to 12 digits in all.
fn pnc_value(vals: &[&str]) -> Option<String> {
    let mut parts = Vec::new();
    for t in vals.iter().take(4) {
        let t = clean_value(t);
        if !t.is_empty() && t.len() <= 9 && t.chars().all(|c| c.is_ascii_digit()) {
            parts.push(t);
        } else {
            break;
        }
    }
    let digits: usize = parts.iter().map(|p| p.len()).sum();
    (8..=12).contains(&digits).then(|| parts.join(" "))
}

/// `Some(())` for power ratings and similar units ("230V", "50Hz", "2000W").
fn looks_like_power(v: &str) -> Option<()> {
    let up = v.to_ascii_uppercase();
    let rest = up.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '-'));
    (rest.len() < up.len()
        && matches!(
            rest,
            "V" | "W"
                | "KW"
                | "HZ"
                | "A"
                | "MA"
                | "VA"
                | "VAC"
                | "VDC"
                | "BAR"
                | "MPA"
                | "L"
                | "KG"
        ))
    .then_some(())
}

/// BSH (Bosch, Siemens, Neff, Gaggenau, Constructa, …) `FD` production code
/// `YYMM` → `YYYY-MM`: the year is `1920 + YY` for `YY` ≥ 70 (1990–2019)
/// and `2020 + YY` below (2020–2089), e.g. `9912` → `2019-12`, `0105` →
/// `2021-05`. `None` when it is not four digits with a month 01–12.
pub fn decode_bsh_fd(code: &str) -> Option<String> {
    let code = code.trim();
    if code.len() != 4 || !code.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let yy: u32 = code[..2].parse().ok()?;
    let mm: u32 = code[2..].parse().ok()?;
    if !(1..=12).contains(&mm) {
        return None;
    }
    let year = if yy >= 70 { 1920 + yy } else { 2020 + yy };
    Some(format!("{year:04}-{mm:02}"))
}

fn plausible(year: u32, month: u32) -> Option<String> {
    ((1970..=2100).contains(&year) && (1..=12).contains(&month))
        .then(|| format!("{year:04}-{month:02}"))
}

/// A month and year in `s`: `MM/YYYY`, `MM.YYYY`, `MM-YYYY`, `YYYY-MM`,
/// `YYYY.MM`, `YYYY/MM` (separators may be surrounded by spaces).
fn month_year(s: &str) -> Option<String> {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let parts: Vec<&str> = compact.split(['/', '.', '-']).collect();
    if parts.len() != 2
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let (a, b) = (parts[0], parts[1]);
    match (a.len(), b.len()) {
        (1 | 2, 4) => plausible(b.parse().ok()?, a.parse().ok()?),
        (4, 1 | 2) => plausible(a.parse().ok()?, b.parse().ok()?),
        _ => None,
    }
}

/// The value tokens after a label at `toks[i..i + n]`: the rest of the line
/// (fillers skipped), or the next line when the label ends its line.
fn value_tokens(lines: &[Vec<String>], li: usize, i: usize, n: usize) -> Vec<&str> {
    let toks = &lines[li];
    let mut j = i + n;
    while j < toks.len() && FILLERS.contains(&label_key(&toks[j]).as_str()) && toks[j].len() <= 7 {
        // "No." / "#" / "-" between label and value.
        if !label_key(&toks[j]).is_empty() && j + 1 >= toks.len() {
            break;
        }
        j += 1;
    }
    if j < toks.len() {
        return toks[j..].iter().map(String::as_str).collect();
    }
    // The next non-empty line (OCR separates blocks with blank lines).
    match lines[li + 1..].iter().find(|l| !l.is_empty()) {
        Some(next) if label_at(next, 0).is_none() => next.iter().map(String::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Parses the OCR text of a nameplate. `extra_brands` are the household's
/// brand names and aliases (in addition to the built-in list).
pub fn parse(text: &str, extra_brands: &[&str]) -> Nameplate {
    let lines: Vec<Vec<String>> = text.lines().map(line_tokens).collect();
    let mut model: Option<(u8, String)> = None;
    let mut serial: Option<(u8, String)> = None;
    let mut fd: Option<String> = None;
    let mut date: Option<String> = None;
    let mut free_date: Option<String> = None;

    for (li, toks) in lines.iter().enumerate() {
        let mut i = 0;
        while i < toks.len() {
            let Some((field, n)) = label_at(toks, i) else {
                // A free-standing month/year ("05/2021").
                if free_date.is_none() {
                    let t = clean_value(&toks[i]);
                    if t.chars().filter(char::is_ascii_digit).count() >= 5 {
                        free_date = month_year(t);
                    }
                }
                i += 1;
                continue;
            };
            let vals = value_tokens(&lines, li, i, n);
            match field {
                Field::Model(p) => {
                    if model.as_ref().is_none_or(|(q, _)| p < *q)
                        && let Some(v) = spaced_model(&vals)
                    {
                        model = Some((p, v));
                    } else if model.as_ref().is_none_or(|(q, _)| p < *q)
                        && let Some(v) = vals.first().map(|v| clean_value(v))
                        && looks_like_power(v).is_none()
                        && label_at(&[v.to_owned()], 0).is_none()
                        && looks_like_model(v, true).is_some()
                    {
                        model = Some((p, v.to_owned()));
                    }
                }
                Field::Serial(p) => {
                    if serial.as_ref().is_none_or(|(q, _)| p < *q)
                        && let Some(v) = vals.first().map(|v| clean_value(v))
                        && is_serial(v)
                    {
                        serial = Some((p, v.to_owned()));
                    }
                }
                Field::Pnc => {
                    if model.is_none()
                        && let Some(v) = pnc_value(&vals)
                    {
                        model = Some((u8::MAX, v));
                    }
                }
                Field::Ignore => {}
                Field::Fd => {
                    if fd.is_none()
                        && let Some(v) = vals.first().map(|v| clean_value(v))
                        && v.len() == 4
                        && v.chars().all(|c| c.is_ascii_digit())
                    {
                        fd = Some(v.to_owned());
                    }
                }
                Field::Date => {
                    if date.is_none() {
                        // "05/2021", "05 / 2021", "2021-05".
                        let joined: String =
                            vals.iter().take(3).copied().collect::<Vec<_>>().join("");
                        date = month_year(clean_value(vals.first().copied().unwrap_or("")))
                            .or_else(|| month_year(&joined));
                    }
                }
            }
            i += n;
        }
    }

    let found = suggest(&SuggestInput {
        text,
        extra_brands: extra_brands.to_vec(),
        ..Default::default()
    });
    let mut out = Nameplate {
        brand: found.brand.map(|b| b.value),
        device_type: found.device_type.map(|t| t.value),
        ..Default::default()
    };
    if let Some((_, m)) = model {
        out.model = Some(m);
        out.model_from_label = true;
    } else if let Some(m) = found.model.filter(|m| m.confidence >= 0.6) {
        let key = normalize_model(&m.value);
        let is_serial = serial
            .as_ref()
            .is_some_and(|(_, s)| normalize_model(s) == key);
        if !is_serial && fd.as_deref() != Some(key.as_str()) {
            out.model = Some(m.value);
        }
    }
    out.serial = serial.map(|(_, s)| s);
    out.production_date = fd.as_deref().and_then(decode_bsh_fd).or(date).or(free_date);
    if out.serial.is_none()
        && let Some(code) = &fd
    {
        out.serial = Some(format!("FD {code}"));
    }
    out.fd = fd;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsh_plate() {
        let p = parse(
            "BOSCH\nE-Nr. SMV4HCX48E/01 FD 9912\nTyp S9KT1B\nZ-Nr. 012345\n220-240 V 50 Hz 2400 W\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Bosch"));
        assert_eq!(p.model.as_deref(), Some("SMV4HCX48E/01"));
        assert!(p.model_from_label);
        assert_eq!(p.serial.as_deref(), Some("012345"));
        assert_eq!(p.fd.as_deref(), Some("9912"));
        assert_eq!(p.production_date.as_deref(), Some("2019-12"));
        assert!(p.is_complete());
        assert_eq!(p.suggested_name().as_deref(), Some("Bosch SMV4HCX48E"));
        assert_eq!(Nameplate::default().suggested_name(), None);
    }

    #[test]
    fn fd_is_the_serial_when_there_is_no_other() {
        let p = parse("SIEMENS\nE-Nr.: WM14N2G1/24\nFD: 0105\n", &[]);
        assert_eq!(p.model.as_deref(), Some("WM14N2G1/24"));
        assert_eq!(p.serial.as_deref(), Some("FD 0105"));
        assert_eq!(p.production_date.as_deref(), Some("2021-05"));
    }

    #[test]
    fn labels_in_other_spellings() {
        let p = parse(
            "Miele & Cie. KG\nTyp WWD320 WPS\nSerial No. 107654321\nMfg date 05/2021\n230 V ~ 50 Hz",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Miele"));
        assert_eq!(p.model.as_deref(), Some("WWD320"));
        assert_eq!(p.serial.as_deref(), Some("107654321"));
        assert_eq!(p.production_date.as_deref(), Some("2021-05"));

        let p = parse(
            "SAMSUNG\nModel Code: WW90T534DAW/S2\nS/N:R2BK7MX12345\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Samsung"));
        assert_eq!(p.model.as_deref(), Some("WW90T534DAW/S2"));
        assert_eq!(p.serial.as_deref(), Some("R2BK7MX12345"));

        let p = parse(
            "AEG\nMod. L7FE86FS  PNC 914 913 482\nSer.No. 01234567\n",
            &[],
        );
        assert_eq!(p.model.as_deref(), Some("L7FE86FS"));
        assert_eq!(p.serial.as_deref(), Some("01234567"));

        let p = parse("Ser.-Nr.: 4711AB12\nN° de série 99887766\n", &[]);
        assert_eq!(p.serial.as_deref(), Some("4711AB12"));
    }

    #[test]
    fn spaced_models_dotted_serials_and_bilingual_labels() {
        let p = parse(
            "LIEBHERR\nType: KB 4310 Index 20B/001\nSerial No: 12.345.678.9\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Liebherr"));
        assert_eq!(p.model.as_deref(), Some("KB 4310"));
        assert!(p.model_from_label);
        assert_eq!(p.serial.as_deref(), Some("12.345.678.9"));

        let p = parse(
            "Miele\nModel G 7100 SC\nMat.-Nr. 11223344\nNr. 123/456789012\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Miele"));
        assert_eq!(p.model.as_deref(), Some("G 7100 SC"));
        assert_eq!(p.serial.as_deref(), Some("123/456789012"));

        // "Mat. Nr." is a material number, never the serial.
        let p = parse("Miele\nModel G 7100 SC\nMat. Nr. 11223344\n", &[]);
        assert_eq!(p.serial, None);

        let p = parse("Model: AB123\nSerial/Série: 7788AA99\n", &[]);
        assert_eq!(p.serial.as_deref(), Some("7788AA99"));

        // A dot not between digits is no serial; spaced models still need a digit part.
        assert_eq!(parse("S/N 12.AB.34\n", &[]).serial, None);
        assert_eq!(parse("Model SC W\n", &[]).model, None);
        // An Electrolux/AEG product number code: all its digit groups,
        // unless a model label says more.
        let p = parse("AEG\nPNC 911 539 123\nS-No 12345678\n", &[]);
        assert_eq!(p.model.as_deref(), Some("911 539 123"));
        let p = parse("AEG\nMod. L7FEE84S\nPNC 914 913 412 00\n", &[]);
        assert_eq!(p.model.as_deref(), Some("L7FEE84S"));
        let p = parse("PNC 914913412\n", &[]);
        assert_eq!(p.model.as_deref(), Some("914913412"));
        // A Bosch/Siemens E-Nr. with spaced groups, with and without the
        // production date after it.
        let p = parse("SIEMENS\nE-Nr.: KG 39 NXI 4A\n", &[]);
        assert_eq!(p.model.as_deref(), Some("KG 39 NXI 4A"));
        let p = parse("E-Nr.: KG 39 NXI 4A FD 9501\n", &[]);
        assert_eq!(p.model.as_deref(), Some("KG 39 NXI 4A"));
        assert_eq!(p.fd.as_deref(), Some("9501"));
        // Single-token models keep their old reading.
        let p = parse("Typ WWD320 WPS\n", &[]);
        assert_eq!(p.model.as_deref(), Some("WWD320"));
    }

    #[test]
    fn manual_cover_text() {
        // A paper manual's cover (smart drawer purge): no labels.
        let p = parse(
            "BOSCH\nDishwasher\nSMV4HCX48E\nInstruction manual\nen\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("Bosch"));
        assert_eq!(p.model.as_deref(), Some("SMV4HCX48E"));
        assert_eq!(p.device_type.as_deref(), Some("Dishwasher"));
    }

    #[test]
    fn value_on_the_next_line() {
        let p = parse(
            "LG\nMODEL\n\nF4WV710P2E\nSERIAL NO.\n\n104KWPH12345\nMFD\n2020.03\n",
            &[],
        );
        assert_eq!(p.brand.as_deref(), Some("LG"));
        assert_eq!(p.model.as_deref(), Some("F4WV710P2E"));
        assert_eq!(p.serial.as_deref(), Some("104KWPH12345"));
        assert_eq!(p.production_date.as_deref(), Some("2020-03"));
    }

    #[test]
    fn e_nr_wins_over_type_and_power_is_ignored() {
        let p = parse("Typ KG39EAICA\nE-Nr. KG39EAICA/45\n2000 W\n", &[]);
        assert_eq!(p.model.as_deref(), Some("KG39EAICA/45"));
        let p = parse("Type 230V\nS/N 50Hz\n", &[]);
        assert_eq!(p.model, None);
        assert_eq!(p.serial, None);
    }

    #[test]
    fn household_brands_and_fallback_model() {
        let p = parse("ACME Appliances\nACME XR2000 Dishwasher", &["ACME"]);
        assert_eq!(p.brand.as_deref(), Some("ACME"));
        assert_eq!(p.model.as_deref(), Some("XR2000"));
        assert!(!p.model_from_label);
        assert_eq!(p.device_type.as_deref(), Some("Dishwasher"));
    }

    #[test]
    fn free_standing_dates() {
        assert_eq!(
            parse("made 11/2019", &[]).production_date.as_deref(),
            Some("2019-11")
        );
        assert_eq!(parse("13/2019", &[]).production_date, None);
        assert_eq!(parse("", &[]), Nameplate::default());
    }

    #[test]
    fn fd_codes() {
        assert_eq!(decode_bsh_fd("9912").as_deref(), Some("2019-12"));
        assert_eq!(decode_bsh_fd("8406").as_deref(), Some("2004-06"));
        assert_eq!(decode_bsh_fd("0105").as_deref(), Some("2021-05"));
        assert_eq!(decode_bsh_fd("9913"), None);
        assert_eq!(decode_bsh_fd("991"), None);
        assert_eq!(decode_bsh_fd("ab12"), None);
    }

    #[test]
    fn month_year_forms() {
        assert_eq!(month_year("05/2021").as_deref(), Some("2021-05"));
        assert_eq!(month_year("2021-5").as_deref(), Some("2021-05"));
        assert_eq!(month_year("5.2021").as_deref(), Some("2021-05"));
        assert_eq!(month_year("2021/13"), None);
        assert_eq!(month_year("1.5"), None);
    }
}
