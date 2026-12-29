//! Slim edition: a PDF per device with the pages in
//! the household's languages, the pinned pages first and, optionally,
//! without generic safety pages; with a cover and a page map back to the
//! originals. Generated as a background job in the print & handover job
//! slot ([`crate::handover::Jobs`], create-then-fetch): one job
//! at a time, kept for an hour.
//!
//! **What goes in.** The device's documents the caller can see,
//! of the manual types [`INCLUDED_TYPES`] (manual, quick guide,
//! installation guide, service manual, and safety documents unless safety
//! pages are left out), stored as files and processed. Receipts and
//! warranty papers are never included, not even a pinned page of one;
//! spec sheets, parts diagrams, other documents, web links and videos are
//! listed on the cover as left out. Pinned pages of any other visible,
//! processed file document are included.
//!
//! **Which pages.** Every page is classified from its stored text
//! ([`classify`]): open language detection ([`lang::detect_any`], every
//! language the app knows, not only the household's: the language stored
//! per page is detected among the household languages only, so it cannot
//! say "another language") gives the household's language, another
//! language, or "unknown" (fewer than 40 letters, e.g. figures, tables of
//! numbers, blank pages, or the detector is not sure). Then ([`decide`]):
//! - pages in a chosen language are kept;
//! - pages in another language are left out;
//! - an unknown page is left out only when the nearest page with a known
//!   language before it **and** the nearest one after it are both in
//!   other languages (a figure inside a French section). Figures next to
//!   a kept section, before the first or after the last text page (covers,
//!   shared figure pages) are kept: when in doubt, a page stays;
//! - a document with no page in a chosen language at all is left out
//!   whole (listed on the cover); one whose pages are all unknown (a scan
//!   without OCR) is kept whole;
//! - with "leave out safety pages", pages recognised as generic safety
//!   boilerplate ([`crate::ai::ingest::is_safety_boilerplate`], the same
//!   rule that keeps them from AI: a safety heading, at least 6 % warning
//!   words, almost no numbers) are left out too.
//!
//! Pinned pages are never left out: they come first, in the device's pin
//! order, and are not repeated in their document's pages.
//!
//! **Memory.** The plan reads one document's page texts at a time and
//! keeps only a verdict per page. The PDF is assembled by PDFium page
//! import (text stays selectable, nothing is rasterised), one source
//! document open at a time and each imported once per job, however many
//! pins split it (shared fonts and pictures are copied once); PDFium
//! copies only the selected pages' objects, but holds every copied stream
//! (pictures of scanned pages included) in memory until the new document
//! is written, at about twice their size. So the job's memory grows with
//! the imported pages, and is bounded by a cap on the sources: the stored
//! PDFs a job imports from add up to at most [`SOURCE_CAP_BYTES`] (counted
//! whole, before import, in the order pinned pages first, then the
//! documents). A document that would push the job over the cap is left
//! out with its pinned pages, listed on the cover and in the result
//! (`too_large`, with its size); later, smaller documents still go in.
//! When no document fits, the slim edition is only its cover and page
//! map, saying why. The single job slot keeps this from running next to a
//! binder or bundle.
//!
//! **Fair use.** The job slot is shared by everyone; a non-admin may start
//! at most [`crate::handover::SLIM_PER_HOUR`] slim editions an hour (429
//! `rate_limited` with `Retry-After` beyond that), so one reader cannot
//! keep the slot for themselves. Admins are not limited.

use std::collections::HashSet;
use std::path::Path;

use manualhive_core::{DocKind, DocStatus, DocType};
use manualhive_db::documents::Document;
use manualhive_db::rusqlite::Connection;
use manualhive_db::{brands, devices, documents, pins};
use manualhive_ingest::lang;
use manualhive_ingest::pdf::AssemblyPart;
use manualhive_ingest::pdfwrite::PdfWriter;
use manualhive_ingest::slimprint::{SlimCover, front_pages, map_rows};
use serde::{Deserialize, Serialize};

use crate::ai::ingest::{is_safety_boilerplate, language_name_of};
use crate::api::ApiError;
use crate::handover::{Output, Progress};

/// Document types a slim edition is made from (safety documents only
/// while safety pages are kept).
pub const INCLUDED_TYPES: &[DocType] = &[
    DocType::Manual,
    DocType::QuickGuide,
    DocType::Installation,
    DocType::ServiceManual,
    DocType::Safety,
];

/// Most languages one slim edition may keep.
pub const MAX_LANGUAGES: usize = 8;

/// Most bytes of stored PDFs one slim edition imports from (see the
/// module docs, **Memory**). PDFium needs about twice the imported bytes
/// at the peak, so 32 MiB keeps the server's peak under the 150 MiB target
/// from an idle of about 60 MiB: `MEASURE_SLIM=1 scripts/measure.sh`
/// slims a 300-page manual plus a 30 MiB image-heavy scan (a 90 MiB one
/// left out) at a peak of about 117 MiB.
pub const SOURCE_CAP_BYTES: u64 = 32 * 1024 * 1024;

/// The documents that do not fit under `cap`: `docs` are `(id, bytes)` in
/// the order they go in (each once). Greedy: a document that would push
/// the total over the cap is left out and the next ones are still tried.
pub fn over_cap(docs: &[(i64, u64)], cap: u64) -> Vec<i64> {
    let mut used = 0u64;
    let mut out = Vec::new();
    for &(id, bytes) in docs {
        match used.checked_add(bytes) {
            Some(total) if total <= cap => used = total,
            _ => out.push(id),
        }
    }
    out
}

/// What the caller asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Languages to keep (ISO 639-1 codes); empty: the household
    /// languages.
    pub languages: Vec<String>,
    /// Leave out generic safety pages (pinned ones stay).
    pub leave_out_safety: bool,
}

/// The language codes to keep: `asked` (checked, lowercase, without
/// repeats), else the household's.
pub fn languages(asked: &[String], household: Vec<String>) -> Result<Vec<String>, String> {
    if asked.is_empty() {
        return Ok(household);
    }
    let mut out: Vec<String> = Vec::new();
    for l in asked {
        let l = l.trim().to_ascii_lowercase();
        if !(2..=3).contains(&l.len()) || !l.chars().all(|c| c.is_ascii_lowercase()) {
            return Err(format!("not a language code: {l:?}"));
        }
        let code = lang::page_code(&l);
        if !out.iter().any(|o| lang::same_language(o, &code)) {
            out.push(code);
        }
    }
    if out.len() > MAX_LANGUAGES {
        return Err(format!("at most {MAX_LANGUAGES} languages"));
    }
    Ok(out)
}

/// A page's language, as far as its text tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// In one of the chosen languages.
    Chosen,
    /// In another language (ISO 639-1).
    Other(String),
    /// Too little text, or the detector is not sure.
    Unknown,
}

/// Classifies a page's text against the chosen languages.
pub fn classify(text: &str, chosen: &[String]) -> Class {
    match lang::detect_any(text) {
        None => Class::Unknown,
        Some(l) if chosen.iter().any(|c| lang::same_language(c, &l)) => Class::Chosen,
        Some(l) => Class::Other(l),
    }
}

/// What happens to a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    /// Left out: in another language (that language, or the nearest
    /// one's for a figure page between two such pages).
    Language(String),
    /// Left out: generic safety page.
    Safety,
}

/// Decides every page of one document (see the module docs): `pages` is
/// `(class, is safety boilerplate)` in page order. `None` when the
/// document has pages in other languages but none in a chosen one (it is
/// left out whole).
pub fn decide(pages: &[(Class, bool)], leave_out_safety: bool) -> Option<Vec<Verdict>> {
    let any_chosen = pages.iter().any(|(c, _)| *c == Class::Chosen);
    let any_other = pages.iter().any(|(c, _)| matches!(c, Class::Other(_)));
    if any_other && !any_chosen {
        return None;
    }
    // The nearest known class before each page.
    let mut before: Vec<Option<&Class>> = Vec::with_capacity(pages.len());
    let mut last = None;
    for (c, _) in pages {
        before.push(last);
        if *c != Class::Unknown {
            last = Some(c);
        }
    }
    let mut after: Vec<Option<&Class>> = vec![None; pages.len()];
    let mut next = None;
    for (i, (c, _)) in pages.iter().enumerate().rev() {
        after[i] = next;
        if *c != Class::Unknown {
            next = Some(c);
        }
    }
    Some(
        pages
            .iter()
            .enumerate()
            .map(|(i, (class, safety))| {
                let lang = match class {
                    Class::Chosen => None,
                    Class::Other(l) => Some(l.clone()),
                    Class::Unknown => match (before[i], after[i]) {
                        (Some(Class::Other(a)), Some(Class::Other(_))) => Some(a.clone()),
                        _ => None,
                    },
                };
                match lang {
                    Some(l) => Verdict::Language(l),
                    None if leave_out_safety && *safety => Verdict::Safety,
                    None => Verdict::Keep,
                }
            })
            .collect(),
    )
}

/// "1–3, 7, 9–12" for sorted page numbers.
pub fn ranges(pages: &[i64]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            end += 1;
            i += 1;
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}–{end}")
        });
        i += 1;
    }
    out.join(", ")
}

/// One slim page and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MappedPage {
    /// 1-based page of the slim edition.
    pub slim_page: usize,
    pub document_id: i64,
    /// 1-based page of the original.
    pub page_no: i64,
    /// A pinned page (at the front).
    pub pinned: bool,
}

/// What became of an included document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocSummary {
    pub document_id: i64,
    pub title: String,
    /// Pages of the original.
    pub pages: i64,
    /// Pages in the slim edition (pinned ones included).
    pub kept: usize,
    /// The kept original pages, e.g. "1–3, 7–62".
    pub ranges: String,
    /// Pages left out for their language, and which languages (in the
    /// order they first appear).
    pub left_out_language: usize,
    pub other_languages: Vec<String>,
    /// Safety pages left out.
    pub left_out_safety: usize,
}

/// A document of the device that is not in the slim edition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeftOutDoc {
    pub document_id: i64,
    pub title: String,
    /// `not_a_manual`, `not_a_file` (web link, video, Paperless),
    /// `not_processed`, `safety_document`, `no_pages_in_languages` or
    /// `too_large` (over [`SOURCE_CAP_BYTES`], with its pinned pages).
    pub reason: &'static str,
    /// `too_large`: the stored PDF's size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// `too_large`: its pinned pages, left out with it.
    #[serde(skip_serializing_if = "is_zero")]
    pub pinned_pages: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The job's result: the page map as data, and what was left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlimResult {
    pub device_id: i64,
    pub languages: Vec<String>,
    pub leave_out_safety: bool,
    /// Cover and page map pages at the front.
    pub front_pages: usize,
    pub total_pages: usize,
    /// Every page after the front pages, in order.
    pub pages: Vec<MappedPage>,
    pub documents: Vec<DocSummary>,
    pub left_out: Vec<LeftOutDoc>,
    /// Receipts and warranty papers of the device (never included).
    pub receipts_left_out: usize,
}

struct PlannedDoc {
    doc: Document,
    title: String,
    total: i64,
    /// Kept pages that are not pinned (1-based, ascending).
    pages: Vec<i64>,
    pinned: usize,
    left_out_language: usize,
    /// In the order they first appear.
    other_languages: Vec<String>,
    left_out_safety: usize,
}

struct Pinned {
    doc: Document,
    title: String,
    page_no: i64,
    pin_title: String,
}

/// Everything a slim job needs, read before it starts.
pub struct Plan {
    device_id: i64,
    device_name: String,
    subtitle: String,
    today: String,
    languages: Vec<String>,
    leave_out_safety: bool,
    pinned: Vec<Pinned>,
    docs: Vec<PlannedDoc>,
    left_out: Vec<LeftOutDoc>,
    receipts: usize,
}

impl Plan {
    /// Bytes of the stored originals it is made from, at most
    /// [`SOURCE_CAP_BYTES`] (for the free-space check: the slim edition is
    /// never larger than what it imports plus its front pages).
    pub fn source_bytes(&self) -> u64 {
        let mut seen = HashSet::new();
        self.docs
            .iter()
            .map(|d| &d.doc)
            .chain(self.pinned.iter().map(|p| &p.doc))
            .filter(|d| seen.insert(d.id))
            .map(|d| u64::try_from(d.size).unwrap_or(0))
            .sum::<u64>()
            .min(SOURCE_CAP_BYTES)
    }

    /// Applies [`SOURCE_CAP_BYTES`]: `bytes` is the size of each source
    /// document's stored PDF. Documents over the cap leave the plan with
    /// their pinned pages and are listed as `too_large`.
    fn cap_sources(&mut self, bytes: &std::collections::HashMap<i64, u64>) {
        let mut order: Vec<(i64, u64)> = Vec::new();
        let mut seen = HashSet::new();
        let ids = self
            .pinned
            .iter()
            .map(|p| p.doc.id)
            .chain(self.docs.iter().map(|d| d.doc.id));
        for id in ids {
            if seen.insert(id) {
                order.push((id, bytes.get(&id).copied().unwrap_or(0)));
            }
        }
        for id in over_cap(&order, SOURCE_CAP_BYTES) {
            let pinned = self.pinned.iter().filter(|p| p.doc.id == id).count();
            let title = self
                .docs
                .iter()
                .find(|d| d.doc.id == id)
                .map(|d| d.title.clone())
                .or_else(|| {
                    self.pinned
                        .iter()
                        .find(|p| p.doc.id == id)
                        .map(|p| p.title.clone())
                })
                .unwrap_or_default();
            self.pinned.retain(|p| p.doc.id != id);
            self.docs.retain(|d| d.doc.id != id);
            self.left_out.push(LeftOutDoc {
                document_id: id,
                title,
                reason: "too_large",
                bytes: bytes.get(&id).copied(),
                pinned_pages: pinned,
            });
        }
    }

    /// Content pages (after the front pages).
    pub fn content_pages(&self) -> usize {
        self.pinned.len() + self.docs.iter().map(|d| d.pages.len()).sum::<usize>()
    }
}

fn doc_title(doc: &Document) -> String {
    manualhive_core::display_title(
        doc.title.as_deref(),
        doc.pdf_metadata
            .as_ref()
            .and_then(|m| m.get("Title"))
            .and_then(|t| t.as_str()),
        &doc.original_filename,
    )
}

fn processed(doc: &Document) -> bool {
    doc.kind == DocKind::File && doc.status == DocStatus::Ready && doc.page_count.unwrap_or(0) > 0
}

fn never_included(doc: &Document) -> bool {
    matches!(doc.doc_type, DocType::Receipt | DocType::Warranty)
}

/// Reads what goes into device `device_id`'s slim edition for a caller who
/// sees `readable` spaces (the guard already checked the device).
pub fn plan(
    conn: &Connection,
    device_id: i64,
    readable: &[i64],
    opts: &Options,
) -> Result<Plan, ApiError> {
    let device = devices::get(conn, device_id)?;
    if !readable.contains(&device.space_id) {
        return Err(ApiError::not_found("device not found"));
    }
    let household = crate::ai::ingest::household_languages(conn)?;
    let chosen = languages(&opts.languages, household).map_err(ApiError::bad_request)?;
    let brand = match device.brand_id {
        Some(id) => Some(brands::get(conn, id)?.name),
        None => None,
    };
    let subtitle = [brand.as_deref(), device.model.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut visible: Vec<Document> = documents::for_device(conn, device_id)?
        .into_iter()
        .filter(|d| readable.contains(&d.space_id))
        .collect();
    let rank = |t: DocType| INCLUDED_TYPES.iter().position(|x| *x == t).unwrap_or(99);
    visible.sort_by_key(|d| rank(d.doc_type));

    // Pinned pages: never left out (but never from a receipt or warranty).
    let mut pinned: Vec<Pinned> = Vec::new();
    let mut pinned_keys: HashSet<(i64, i64)> = HashSet::new();
    for pin in pins::for_device(conn, device_id)? {
        let Some(doc) = visible.iter().find(|d| d.id == pin.document_id) else {
            continue;
        };
        if never_included(doc)
            || !processed(doc)
            || pin.page_no < 1
            || pin.page_no > doc.page_count.unwrap_or(0)
            || !pinned_keys.insert((doc.id, pin.page_no))
        {
            continue;
        }
        pinned.push(Pinned {
            doc: doc.clone(),
            title: doc_title(doc),
            page_no: pin.page_no,
            pin_title: pin.title,
        });
    }

    let mut docs = Vec::new();
    let mut left_out = Vec::new();
    let mut receipts = 0;
    let mut pages_stmt =
        conn.prepare("SELECT page_no, text FROM pages WHERE document_id = ?1 ORDER BY page_no")?;
    for doc in visible {
        let title = doc_title(&doc);
        let reason = if never_included(&doc) {
            receipts += 1;
            continue;
        } else if !INCLUDED_TYPES.contains(&doc.doc_type) {
            Some("not_a_manual")
        } else if doc.kind != DocKind::File {
            Some("not_a_file")
        } else if !processed(&doc) {
            Some("not_processed")
        } else if doc.doc_type == DocType::Safety && opts.leave_out_safety {
            Some("safety_document")
        } else {
            None
        };
        if let Some(reason) = reason {
            left_out.push(LeftOutDoc {
                document_id: doc.id,
                title,
                reason,
                bytes: None,
                pinned_pages: 0,
            });
            continue;
        }
        let total = doc.page_count.unwrap_or(0);
        // One document's texts at a time; only the verdicts are kept.
        let mut classes: Vec<(Class, bool)> =
            vec![(Class::Unknown, false); usize::try_from(total).unwrap_or(0)];
        let rows = pages_stmt.query_map([doc.id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (page_no, text) = row?;
            if let Some(slot) = usize::try_from(page_no - 1)
                .ok()
                .and_then(|i| classes.get_mut(i))
            {
                *slot = (classify(&text, &chosen), is_safety_boilerplate(&text));
            }
        }
        let Some(verdicts) = decide(&classes, opts.leave_out_safety) else {
            left_out.push(LeftOutDoc {
                document_id: doc.id,
                title,
                reason: "no_pages_in_languages",
                bytes: None,
                pinned_pages: 0,
            });
            continue;
        };
        let mut planned = PlannedDoc {
            pinned: pinned.iter().filter(|p| p.doc.id == doc.id).count(),
            doc,
            title,
            total,
            pages: Vec::new(),
            left_out_language: 0,
            other_languages: Vec::new(),
            left_out_safety: 0,
        };
        for (i, v) in verdicts.into_iter().enumerate() {
            let page_no = i as i64 + 1;
            if pinned_keys.contains(&(planned.doc.id, page_no)) {
                continue;
            }
            match v {
                Verdict::Keep => planned.pages.push(page_no),
                Verdict::Language(l) => {
                    planned.left_out_language += 1;
                    if !planned.other_languages.contains(&l) {
                        planned.other_languages.push(l);
                    }
                }
                Verdict::Safety => planned.left_out_safety += 1,
            }
        }
        docs.push(planned);
    }
    drop(pages_stmt);
    let plan = Plan {
        device_id,
        device_name: device.name,
        subtitle,
        today: manualhive_db::maintenance::today(conn)?,
        languages: chosen,
        leave_out_safety: opts.leave_out_safety,
        pinned,
        docs,
        left_out,
        receipts,
    };
    if plan.content_pages() == 0 {
        return Err(ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "nothing_to_include",
            "this device has no processed manual pages in the chosen languages, and no pinned \
             pages",
        ));
    }
    Ok(plan)
}

fn language_list(codes: &[String]) -> String {
    let names: Vec<&str> = codes.iter().map(|c| language_name_of(c)).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "90.4 MB" (MiB, as file managers show it).
fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 10.0 || mb.fract() == 0.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn cover(plan: &Plan) -> SlimCover {
    let mut included = Vec::new();
    if !plan.pinned.is_empty() {
        let list: Vec<String> = plan
            .pinned
            .iter()
            .map(|p| format!("{} ({}, p. {})", p.pin_title, p.title, p.page_no))
            .collect();
        included.push(("Pinned pages".to_owned(), list.join("; ")));
    }
    let mut left_out = Vec::new();
    for d in &plan.docs {
        included.push((
            d.title.clone(),
            if d.pages.is_empty() {
                format!("only its pinned pages (of {} pages)", d.total)
            } else {
                format!(
                    "p. {} ({} of {} pages)",
                    ranges(&d.pages),
                    d.pages.len() + d.pinned,
                    d.total
                )
            },
        ));
        if d.left_out_language > 0 {
            left_out.push(format!(
                "{}: {} in other languages ({})",
                d.title,
                plural(d.left_out_language, "page", "pages"),
                language_list(&d.other_languages)
            ));
        }
        if d.left_out_safety > 0 {
            left_out.push(format!(
                "{}: {} of generic safety instructions",
                d.title,
                plural(d.left_out_safety, "page", "pages")
            ));
        }
    }
    for d in &plan.left_out {
        let why = match d.reason {
            "not_a_manual" => "not a manual",
            "not_a_file" => "a web link or video, not a stored file",
            "not_processed" => "not processed yet",
            "safety_document" => "a safety document (safety pages left out)",
            "too_large" => {
                left_out.push(format!(
                    "{}: too large for a slim edition ({}; at most {} of manuals go into one){}",
                    d.title,
                    megabytes(d.bytes.unwrap_or(0)),
                    megabytes(SOURCE_CAP_BYTES),
                    match d.pinned_pages {
                        0 => String::new(),
                        n => format!(", with its {}", plural(n, "pinned page", "pinned pages")),
                    }
                ));
                continue;
            }
            _ => "no pages in the chosen languages",
        };
        left_out.push(format!("{}: {why}", d.title));
    }
    if plan.receipts > 0 {
        left_out.push(format!(
            "{}: never included",
            plural(
                plan.receipts,
                "receipt or warranty paper",
                "receipts and warranty papers"
            )
        ));
    }
    SlimCover {
        device: plan.device_name.clone(),
        subtitle: plan.subtitle.clone(),
        date_line: format!("Made on {}", plan.today),
        languages: format!("Languages: {}", language_list(&plan.languages)),
        safety_line: if plan.leave_out_safety {
            "Safety pages: generic safety pages left out (pinned pages always stay)".into()
        } else {
            "Safety pages: kept".into()
        },
        included,
        left_out,
    }
}

/// Makes the slim edition of `plan` at `path` (blocking).
pub fn run(
    mut plan: Plan,
    ingest: &manualhive_ingest::Ingest,
    path: &Path,
    progress: &Progress,
) -> std::io::Result<Output> {
    let io = |e: manualhive_ingest::IngestError| std::io::Error::other(e.to_string());
    let engine = manualhive_ingest::pdf::engine().map_err(io)?;
    // The stored PDFs and their sizes, then the cap (before anything is
    // imported). Errors name the document, never the store path.
    let mut sources: std::collections::HashMap<i64, std::path::PathBuf> = Default::default();
    let mut sizes: std::collections::HashMap<i64, u64> = Default::default();
    for (doc, title) in plan
        .pinned
        .iter()
        .map(|p| (&p.doc, &p.title))
        .chain(plan.docs.iter().map(|d| (&d.doc, &d.title)))
    {
        if sources.contains_key(&doc.id) {
            continue;
        }
        let unreadable = |e: &dyn std::fmt::Display| {
            std::io::Error::other(format!("{title} cannot be read ({e})"))
        };
        let path = ingest.source_pdf(doc).map_err(|e| unreadable(&e))?;
        let len = std::fs::metadata(&path).map_err(|e| unreadable(&e))?.len();
        sizes.insert(doc.id, len);
        sources.insert(doc.id, path);
    }
    plan.cap_sources(&sizes);
    // Content pages in order: pinned first, then each document's.
    let mut order: Vec<(&Document, &str, i64, String)> = Vec::new();
    for p in &plan.pinned {
        order.push((
            &p.doc,
            &p.title,
            p.page_no,
            format!("Pinned: {}", p.pin_title),
        ));
    }
    for d in &plan.docs {
        for &n in &d.pages {
            order.push((&d.doc, &d.title, n, String::new()));
        }
    }
    let map_input: Vec<(String, i64, String)> = order
        .iter()
        .map(|(_, t, n, note)| ((*t).to_owned(), *n, note.clone()))
        .collect();
    // The front pages' count fixes the slim page numbers in the map; the
    // layout's length does not depend on them, but check anyway.
    let cover = cover(&plan);
    let mut front_count = 1;
    let mut front = Vec::new();
    for _ in 0..4 {
        front = front_pages(&cover, &map_rows(front_count + 1, &map_input));
        if front.len() == front_count {
            break;
        }
        front_count = front.len();
    }
    if front.len() != front_count {
        return Err(std::io::Error::other("the page map does not settle"));
    }
    let front_path = path.with_extension("front.pdf");
    let _cleanup = RemoveOnDrop(&front_path);
    {
        let mut w = PdfWriter::new(std::io::BufWriter::new(std::fs::File::create(&front_path)?))?;
        for page in &front {
            w.add_page(page)?;
        }
        std::io::Write::flush(&mut w.finish(&[], &[])?)?;
    }
    drop(front);

    // Parts in output order: the front pages, consecutive pinned pages of
    // one document, then each document. The engine imports each source
    // file once (its pinned and kept pages in one call) and only then puts
    // the pages in this order, so a document split by pins does not copy
    // its shared fonts and pictures once per part (the cap counts each
    // document once).
    let mut parts = vec![AssemblyPart {
        path: front_path.clone(),
        name: "the cover".to_owned(),
        pages: (0..front_count).collect(),
    }];
    let source = |doc: &Document| {
        sources
            .get(&doc.id)
            .cloned()
            .ok_or_else(|| std::io::Error::other("a source document is missing"))
    };
    for p in &plan.pinned {
        let path = source(&p.doc)?;
        let index = usize::try_from(p.page_no - 1).unwrap_or(0);
        let joins = parts.len() > 1 && parts.last().is_some_and(|l| l.path == path);
        match parts.last_mut() {
            Some(last) if joins => last.pages.push(index),
            _ => parts.push(AssemblyPart {
                path,
                name: p.title.clone(),
                pages: vec![index],
            }),
        }
    }
    for d in &plan.docs {
        if d.pages.is_empty() {
            continue;
        }
        parts.push(AssemblyPart {
            path: source(&d.doc)?,
            name: d.title.clone(),
            pages: d
                .pages
                .iter()
                .map(|n| usize::try_from(n - 1).unwrap_or(0))
                .collect(),
        });
    }
    progress.set_total(manualhive_ingest::pdf::assembly_steps(&parts) + 1);
    progress.step();
    let total = engine
        .assemble(&parts, path, || progress.step())
        .map_err(io)?;

    let pages: Vec<MappedPage> = order
        .iter()
        .enumerate()
        .map(|(i, (doc, _, n, note))| MappedPage {
            slim_page: front_count + i + 1,
            document_id: doc.id,
            page_no: *n,
            pinned: !note.is_empty(),
        })
        .collect();
    if total != front_count + pages.len() {
        return Err(std::io::Error::other(format!(
            "the slim edition has {total} pages, {} expected",
            front_count + pages.len()
        )));
    }
    let result = SlimResult {
        device_id: plan.device_id,
        languages: plan.languages.clone(),
        leave_out_safety: plan.leave_out_safety,
        front_pages: front_count,
        total_pages: total,
        pages,
        documents: plan
            .docs
            .iter()
            .map(|d| DocSummary {
                document_id: d.doc.id,
                title: d.title.clone(),
                pages: d.total,
                kept: d.pages.len() + d.pinned,
                ranges: ranges(&d.pages),
                left_out_language: d.left_out_language,
                other_languages: d.other_languages.clone(),
                left_out_safety: d.left_out_safety,
            })
            .collect(),
        left_out: plan.left_out.clone(),
        receipts_left_out: plan.receipts,
    };
    let name = crate::ownership::names::segment(&plan.device_name, "Device", 60);
    Ok(Output {
        filename: format!("Slim edition - {name} - {}.pdf", plan.today),
        content_type: "application/pdf",
        bytes: std::fs::metadata(path)?.len(),
        result: Some(serde_json::to_value(result).map_err(std::io::Error::other)?),
    })
}

struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> (Class, bool) {
        match s {
            "k" => (Class::Chosen, false),
            "s" => (Class::Chosen, true),
            "?" => (Class::Unknown, false),
            other => (Class::Other(other.to_owned()), false),
        }
    }

    fn verdicts(pages: &[&str], safety: bool) -> Option<String> {
        let pages: Vec<(Class, bool)> = pages.iter().map(|s| c(s)).collect();
        decide(&pages, safety).map(|v| {
            v.iter()
                .map(|v| match v {
                    Verdict::Keep => 'K',
                    Verdict::Language(_) => 'L',
                    Verdict::Safety => 'S',
                })
                .collect()
        })
    }

    #[test]
    fn unknown_pages_follow_their_neighbours() {
        // Cover and figures first, a chosen section, a figure on the
        // border, a French section with a figure inside, the back cover.
        let pages = [
            "?", "?", "k", "?", "k", "?", "fr", "?", "fr", "?", "es", "?",
        ];
        assert_eq!(verdicts(&pages, false).unwrap(), "KKKKKKLLLLLK");
        // A figure between two foreign pages in different languages goes.
        assert_eq!(verdicts(&["k", "fr", "?", "es"], false).unwrap(), "KLLL");
        // Only unknown pages (a scan without OCR): all kept.
        assert_eq!(verdicts(&["?", "?"], false).unwrap(), "KK");
        assert_eq!(verdicts(&[], false).unwrap(), "");
    }

    #[test]
    fn a_document_without_chosen_pages_is_left_out_whole() {
        assert_eq!(verdicts(&["?", "fr", "?", "it", "?"], false), None);
    }

    #[test]
    fn safety_pages_go_only_when_asked() {
        assert_eq!(verdicts(&["s", "k", "?", "fr"], false).unwrap(), "KKKL");
        assert_eq!(verdicts(&["s", "k", "?", "fr"], true).unwrap(), "SKKL");
    }

    #[test]
    fn classes_come_from_open_detection() {
        let chosen = vec!["en".to_owned(), "de".to_owned()];
        let en = "Open the door and put the laundry loosely into the drum before you start.";
        let it = "Aprite lo sportello e mettete il bucato nel cestello senza schiacciarlo mai.";
        assert_eq!(classify(en, &chosen), Class::Chosen);
        assert_eq!(classify(it, &chosen), Class::Other("it".into()));
        assert_eq!(classify("Fig. 3", &chosen), Class::Unknown);
    }

    #[test]
    fn languages_are_checked() {
        let household = vec!["en".to_owned()];
        assert_eq!(languages(&[], household.clone()).unwrap(), ["en"]);
        assert_eq!(
            languages(&["DE".into(), "deu".into(), "fr".into()], household.clone()).unwrap(),
            ["de", "fr"]
        );
        assert!(languages(&["english".into()], household.clone()).is_err());
        assert!(languages(&["e1".into()], household.clone()).is_err());
        let many: Vec<String> = ["en", "de", "fr", "es", "it", "nl", "pl", "sv", "da"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert!(languages(&many, household).is_err());
    }

    #[test]
    fn documents_over_the_cap_are_skipped_greedily() {
        let mb = 1024 * 1024;
        assert_eq!(
            over_cap(
                &[(1, 90 * mb), (2, 20 * mb), (3, 10 * mb), (4, 5 * mb)],
                32 * mb
            ),
            [1, 4]
        );
        assert_eq!(over_cap(&[(1, 32 * mb)], 32 * mb), Vec::<i64>::new());
        assert_eq!(over_cap(&[(1, u64::MAX), (2, 1)], 32 * mb), [1]);
        assert_eq!(megabytes(32 * mb), "32 MB");
        assert_eq!(megabytes(90 * mb + mb / 2), "90 MB");
        assert_eq!(megabytes(3 * mb / 2), "1.5 MB");
    }

    #[test]
    fn page_ranges_read_as_text() {
        assert_eq!(ranges(&[1, 2, 3, 7, 9, 10]), "1–3, 7, 9–10");
        assert_eq!(ranges(&[]), "");
    }
}
