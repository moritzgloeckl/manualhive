//! Builds the binder PDF, the handover bundle ZIP and the continuity kit
//! from one consistent read of the library ([`Library`]).

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;

use manualhive_core::{DocKind, DocType};
use manualhive_db::code_cards::{self, Card, CardStatus};
use manualhive_db::documents::Document;
use manualhive_db::essentials::{self, Essential};
use manualhive_db::locations::{self, Location};
use manualhive_db::maintenance::{self, Task};
use manualhive_db::pins::{self, Pin};
use manualhive_db::rusqlite::Connection;
use manualhive_db::warranty::{Attachment, AttachmentKind};
use manualhive_ingest::Ingest;
use manualhive_ingest::binder::{
    self, CodeLine, Continuity, Cover, DeviceSheet, EXCERPT_MAX_PX, Excerpt, MAX_EXCERPTS,
};
use manualhive_ingest::pdfwrite::{Bookmark, ColorSpace, Image, ImageFilter, PdfWriter};
use serde::Serialize;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::{Progress, Scope, Settings};
use crate::ownership::names::{self, Claimed, MAX_DIR_BYTES};
use crate::ownership::{Catalog, CatalogDevice, LOCATION_SEPARATOR, link_stub_html, location_path};

/// Device names and location labels in the binder (headings, contents,
/// bookmarks) are cut to this many characters.
const MAX_NAME_CHARS: usize = 120;

/// `text` cut to [`MAX_NAME_CHARS`], with "…" when cut.
fn short(text: &str) -> String {
    match text.char_indices().nth(MAX_NAME_CHARS) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_owned(),
    }
}

/// JPEG quality of the rendered page excerpts.
const EXCERPT_QUALITY: u8 = 80;

/// Everything the outputs need, read in one transaction. Holds texts and
/// ids only (no file contents, no credentials).
///
/// Outputs are generated from a `Library` only. A redacted job works on
/// the copy [`super::redact::redacted`] returns, which already lacks
/// prices, receipts and amounts in free text; the builders below do not
/// scrub anything themselves.
pub struct Library {
    pub settings: Settings,
    /// `YYYY-MM-DD` (UTC).
    pub today: String,
    pub catalog: Catalog,
    pub essentials: Vec<Essential>,
    pub locations: HashMap<i64, Location>,
    pub(crate) pins: HashMap<i64, Vec<Pin>>,
    pub(super) cards: HashMap<i64, Vec<Card>>,
    pub(super) tasks: HashMap<i64, Vec<Task>>,
    /// Cheat sheets as readers see them, when the binder includes
    /// them ([`Library::load_cheat_sheets`]).
    pub(super) cheat: HashMap<i64, crate::cheat::Sheet>,
    /// Device notes ("Filter: Claris Smart"), when loaded
    /// ([`Library::load_notes`]; share links).
    pub(crate) notes: HashMap<i64, Vec<manualhive_db::notes::Note>>,
    /// Set by [`super::redact::redacted`] only.
    pub(super) redacted: bool,
}

impl Library {
    /// Loads what lives in `spaces` (the caller's spaces).
    pub fn load(conn: &mut Connection, spaces: &[i64]) -> manualhive_db::Result<Library> {
        let tx = conn.transaction()?;
        let mut catalog = Catalog::load(&tx)?;
        catalog.retain_spaces(spaces);
        let mut pins = HashMap::new();
        let mut cards = HashMap::new();
        let mut tasks = HashMap::new();
        for d in &catalog.devices {
            let id = d.device.id;
            pins.insert(id, pins::for_device(&tx, id)?);
            let mut confirmed: Vec<Card> = code_cards::for_device(&tx, id)?
                .into_iter()
                .filter(|c| c.status == CardStatus::Confirmed)
                .collect();
            confirmed.sort_by(|a, b| {
                code_cards::key_order(&a.code_key).cmp(&code_cards::key_order(&b.code_key))
            });
            cards.insert(id, confirmed);
            tasks.insert(id, maintenance::for_device(&tx, id)?);
        }
        let library = Library {
            settings: manualhive_db::settings::get(&tx, super::SETTINGS_KEY)?.unwrap_or_default(),
            today: maintenance::today(&tx)?,
            essentials: essentials::list_in(&tx, spaces)?,
            locations: locations::all(&tx)?
                .into_iter()
                .filter(|l| spaces.contains(&l.space_id))
                .map(|l| (l.id, l))
                .collect(),
            catalog,
            pins,
            cards,
            tasks,
            cheat: HashMap::new(),
            notes: HashMap::new(),
            redacted: false,
        };
        tx.commit()?;
        Ok(library)
    }

    /// Loads every device's cheat sheet as readers see it (never AI text
    /// an editor did not approve).
    pub fn load_cheat_sheets(&mut self, conn: &Connection) -> manualhive_db::Result<()> {
        let none = HashSet::new();
        for d in &self.catalog.devices {
            let id = d.device.id;
            let sheet = crate::cheat::build(conn, id, crate::cheat::Audience::Reader, &none)?;
            self.cheat.insert(id, sheet);
        }
        Ok(())
    }

    /// Loads the device notes of every device (not page notes).
    pub fn load_notes(&mut self, conn: &Connection) -> manualhive_db::Result<()> {
        for d in &self.catalog.devices {
            let id = d.device.id;
            self.notes
                .insert(id, manualhive_db::notes::for_device(conn, id)?);
        }
        Ok(())
    }

    /// Devices in binder order: by location path (devices without a
    /// location last), then by name.
    pub fn ordered_devices(&self) -> Vec<&CatalogDevice> {
        let mut list: Vec<&CatalogDevice> = self.catalog.devices.iter().collect();
        list.sort_by_cached_key(|d| {
            (
                d.location.is_empty(),
                d.location
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect::<Vec<_>>(),
                d.device.name.to_lowercase(),
                d.device.id,
            )
        });
        list
    }

    /// The devices a bundle covers (a location includes its sub-locations).
    pub fn scoped(&self, scope: Scope) -> Vec<&CatalogDevice> {
        let all = self.ordered_devices();
        match scope {
            Scope::Device(id) => all.into_iter().filter(|d| d.device.id == id).collect(),
            Scope::Location(root) => all
                .into_iter()
                .filter(|d| {
                    let mut cur = d.device.location_id;
                    let mut seen = HashSet::new();
                    while let Some(id) = cur {
                        if id == root {
                            return true;
                        }
                        if !seen.insert(id) {
                            break;
                        }
                        cur = self.locations.get(&id).and_then(|l| l.parent_id);
                    }
                    false
                })
                .collect(),
        }
    }

    /// A scope's display name ("Kitchen", "Dishwasher").
    pub fn scope_name(&self, scope: Scope) -> Option<String> {
        match scope {
            Scope::Device(id) => self
                .catalog
                .devices
                .iter()
                .find(|d| d.device.id == id)
                .map(|d| d.device.name.clone()),
            Scope::Location(id) => {
                let path = location_path(&self.locations, Some(id));
                (!path.is_empty()).then(|| path.join(LOCATION_SEPARATOR))
            }
        }
    }

    /// Whether this is the redacted copy (prices and receipts left out).
    pub fn is_redacted(&self) -> bool {
        self.redacted
    }

    /// The copy every redacted output is generated from.
    pub fn redacted(self) -> Library {
        super::redact::redacted(self)
    }

    fn documents(&self) -> HashMap<i64, &Document> {
        self.catalog.documents.iter().map(|d| (d.id, d)).collect()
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

/// "649.00 EUR" from minor units.
pub fn money(cents: i64, currency: Option<&str>) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let c = cents.unsigned_abs();
    let amount = format!("{sign}{}.{:02}", c / 100, c % 100);
    match currency {
        Some(cur) => format!("{amount} {cur}"),
        None => amount,
    }
}

fn custom_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The device's custom fields as text.
fn custom_fields(d: &CatalogDevice) -> Vec<(String, String)> {
    d.device
        .custom_fields
        .iter()
        .map(|(k, v)| (k.clone(), custom_value(v)))
        .filter(|(_, v)| !v.trim().is_empty())
        .collect()
}

fn location_label(d: &CatalogDevice) -> String {
    short(&d.location_label().unwrap_or_else(|| "No location".into()))
}

/// Turns house-essential Markdown into plain text: headings, emphasis and
/// code marks dropped, `[text](url)` → `text (url)`.
pub fn plain_markdown(md: &str) -> String {
    let mut out = String::new();
    for line in md.lines() {
        let line = line.trim_start();
        let line = line.trim_start_matches('#').trim_start();
        let line = if let Some(rest) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
            format!("• {rest}")
        } else {
            line.to_owned()
        };
        let mut s = String::new();
        let mut rest = line.as_str();
        while let Some(open) = rest.find('[') {
            let Some(close) = rest[open..].find("](").map(|c| open + c) else {
                break;
            };
            let Some(end) = rest[close..].find(')').map(|e| close + e) else {
                break;
            };
            s.push_str(&rest[..open]);
            s.push_str(&rest[open + 1..close]);
            s.push_str(" (");
            s.push_str(&rest[close + 2..end]);
            s.push(')');
            rest = &rest[end + 1..];
        }
        s.push_str(rest);
        let s: String = s.chars().filter(|c| !matches!(c, '*' | '`')).collect();
        let s = s.replace("__", "");
        out.push_str(&s);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// A device's binder page content (without excerpt images).
fn sheet(lib: &Library, d: &CatalogDevice, base: &str) -> DeviceSheet {
    let dev = &d.device;
    let docs = lib.documents();
    let mut facts: Vec<(String, String)> = Vec::new();
    let mut push = |label: &str, value: Option<String>| {
        if let Some(v) = value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            facts.push((label.to_owned(), v));
        }
    };
    push("Brand", d.brand.clone());
    push("Model", dev.model.clone());
    push("Serial number", dev.serial.clone());
    let kind: Vec<&str> = [dev.category.as_deref(), dev.device_type.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .collect();
    push("Type", (!kind.is_empty()).then(|| kind.join(", ")));
    let bought = match (&dev.purchase_date, &dev.seller) {
        (Some(date), Some(seller)) => Some(format!("{date} from {seller}")),
        (Some(date), None) => Some(date.clone()),
        (None, Some(seller)) => Some(format!("from {seller}")),
        (None, None) => None,
    };
    push("Bought", bought);
    push(
        "Price paid",
        dev.price_cents.map(|c| money(c, dev.currency.as_deref())),
    );
    for (k, v) in custom_fields(d) {
        push(&k, Some(v));
    }
    let manuals: Vec<String> = lib
        .catalog
        .links
        .iter()
        .filter(|(dv, _)| *dv == dev.id)
        .filter_map(|(_, doc)| docs.get(doc))
        .filter(|doc| doc.doc_type != DocType::Receipt)
        .map(|doc| doc_title(doc))
        .collect();
    push(
        "Documents",
        (!manuals.is_empty()).then(|| manuals.join("; ")),
    );

    let mut warranty = Vec::new();
    let until = match &dev.warranty_end {
        Some(end) if end.as_str() < lib.today.as_str() => format!("{end} (ended)"),
        Some(end) => format!("{end} (active)"),
        None => "not recorded".into(),
    };
    warranty.push(("Until".to_owned(), until));
    if let Some(start) = dev.warranty_start.as_ref().or(dev.purchase_date.as_ref()) {
        warranty.push(("From".to_owned(), start.clone()));
    }
    if let Some(notes) = dev.warranty_notes.as_ref().filter(|n| !n.trim().is_empty()) {
        warranty.push(("Extended warranty".to_owned(), notes.clone()));
    }

    let codes = lib
        .cards
        .get(&dev.id)
        .map(|cards| {
            cards
                .iter()
                .map(|c| CodeLine {
                    code: c.code.clone(),
                    meaning: c.meaning.clone(),
                    remedy: c.remedy.clone(),
                    page_ref: c.page_no.map(|p| format!("p. {p}")),
                })
                .collect()
        })
        .unwrap_or_default();
    let tasks = lib
        .tasks
        .get(&dev.id)
        .map(|tasks| tasks.iter().map(task_line).collect())
        .unwrap_or_default();
    DeviceSheet {
        location: location_label(d),
        name: short(&dev.name),
        subtitle: short(&d.brand_model()),
        url: device_url(base, dev.id),
        facts,
        warranty,
        excerpts: Vec::new(),
        codes,
        tasks,
    }
}

fn task_line(t: &Task) -> String {
    let unit = t.unit.as_str();
    let every = if t.every == 1 {
        format!("every {unit}")
    } else {
        format!("every {} {unit}s", t.every)
    };
    let mut s = format!("{} — {every} — next {}", t.title, t.next_due);
    if let Some(last) = &t.last_done {
        s.push_str(&format!(" (last done {last})"));
    }
    if let Some(who) = &t.assignee_name {
        s.push_str(&format!(" — {who}"));
    }
    s
}

/// The device in the app.
pub fn device_url(base: &str, id: i64) -> String {
    format!("{base}/device/{id}")
}

/// Renders one page of a stored document within [`EXCERPT_MAX_PX`] as a
/// JPEG. The document is opened, rendered and closed here (one at a time,
/// as a background PDFium user); `None` when it cannot be rendered
/// (no PDFium, a link, a damaged file).
fn render_page(ingest: &Ingest, doc: &Document, page_no: i64) -> Option<Image> {
    if doc.kind != DocKind::File {
        return None;
    }
    let engine = manualhive_ingest::pdf::engine().ok()?;
    let index = usize::try_from(page_no.checked_sub(1)?).ok()?;
    let path = ingest.source_pdf(doc).ok()?;
    let rgb = {
        let pdf = engine.lock_background().open(&path).ok()?;
        if index >= pdf.page_count() {
            return None;
        }
        pdf.render(index, EXCERPT_MAX_PX.0, EXCERPT_MAX_PX.1).ok()?
    };
    let mut data = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, EXCERPT_QUALITY)
        .encode_image(&rgb)
        .ok()?;
    Some(Image {
        width: rgb.width(),
        height: rgb.height(),
        color: ColorSpace::Rgb,
        filter: ImageFilter::Dct,
        data,
    })
}

/// The pinned pages of a device; only the first [`MAX_EXCERPTS`] are
/// rendered (the page shows no more).
fn excerpts(lib: &Library, ingest: &Ingest, device_id: i64) -> Vec<Excerpt> {
    let docs = lib.documents();
    lib.pins
        .get(&device_id)
        .map(|pins| {
            pins.iter()
                .enumerate()
                .map(|(i, p)| {
                    let doc = docs.get(&p.document_id);
                    let image = match doc {
                        Some(doc) if i < MAX_EXCERPTS => render_page(ingest, doc, p.page_no),
                        _ => None,
                    };
                    Excerpt {
                        image,
                        title: p.title.clone(),
                        page_ref: match doc {
                            Some(doc) => format!("{}, p. {}", doc_title(doc), p.page_no),
                            None => format!("p. {}", p.page_no),
                        },
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What a binder holds.
pub struct BinderPlan<'a> {
    /// "House binder", "Handover: Kitchen".
    pub title: String,
    pub devices: Vec<&'a CatalogDevice>,
    /// Include the house essentials (the full binder does; bundles don't).
    pub essentials: bool,
}

/// Page ranges as "p. 4" or "p. 4–6".
fn pages(first: usize, last: usize) -> String {
    if first == last {
        format!("p. {first}")
    } else {
        format!("p. {first}–{last}")
    }
}

/// Writes a binder PDF into `out`; returns the page count. Pages are
/// written (and their images dropped) one at a time.
pub fn write_binder<W: Write>(
    lib: &Library,
    ingest: &Ingest,
    base: &str,
    plan: &BinderPlan<'_>,
    out: W,
    progress: &Progress,
    set_total: bool,
) -> io::Result<usize> {
    let household = lib.settings.household().to_owned();
    let footer = format!("{household} · {} · {}", plan.title, lib.today);
    let essentials: Vec<binder::Essential> = if plan.essentials {
        lib.essentials
            .iter()
            .map(|e| binder::Essential {
                title: e.title.clone(),
                body: plain_markdown(&e.body),
                place: essential_place(lib, e),
            })
            .collect()
    } else {
        Vec::new()
    };
    let essential_pages = if plan.essentials {
        binder::essentials_pages(&essentials, &footer, 2)
    } else {
        Vec::new()
    };
    let first_device = 2 + essential_pages.len();

    // Contents: essentials, then each location group with its pages.
    let mut contents = Vec::new();
    let mut bookmarks = vec![Bookmark {
        level: 0,
        title: "Cover".into(),
        page: 0,
    }];
    if !essential_pages.is_empty() {
        contents.push((
            "House essentials".to_owned(),
            pages(2, 1 + essential_pages.len()),
        ));
        bookmarks.push(Bookmark {
            level: 0,
            title: "House essentials".into(),
            page: 1,
        });
    }
    // (label, first page, last page, devices).
    let mut groups: Vec<(String, usize, usize, usize)> = Vec::new();
    let mut page = first_device;
    for d in &plan.devices {
        let label = location_label(d);
        // A device's page, then its cheat sheet when the binder has them.
        let last = page + usize::from(lib.cheat.contains_key(&d.device.id));
        match groups.last_mut() {
            Some((l, _, end, n)) if *l == label => {
                *end = last;
                *n += 1;
            }
            _ => groups.push((label, page, last, 1)),
        }
        page = last + 1;
    }
    for (label, first, last, n) in &groups {
        let n = *n;
        contents.push((
            format!("{label} ({n} device{})", if n == 1 { "" } else { "s" }),
            pages(*first, *last),
        ));
    }
    if set_total {
        progress.set_total(1 + essential_pages.len() + plan.devices.len());
    }

    let mut w = PdfWriter::new(out)?;
    let cover = binder::cover_page(&Cover {
        household: household.clone(),
        title: plan.title.clone(),
        date_line: format!("Printed on {} with Manual Hive", lib.today),
        url: base.to_owned(),
        contents,
        note: lib.redacted.then(|| {
            "Prices, receipts and texts that mention an amount are left out of this copy."
                .to_owned()
        }),
    });
    w.add_page(&cover)?;
    progress.step();
    for page in &essential_pages {
        w.add_page(page)?;
        progress.step();
    }
    let mut last_group: Option<String> = None;
    for d in &plan.devices {
        let mut s = sheet(lib, d, base);
        s.excerpts = excerpts(lib, ingest, d.device.id);
        let page_no = w.page_count() + 1;
        let page = binder::device_page(&s, &footer, page_no);
        drop(s);
        let index = w.add_page(&page)?;
        drop(page);
        if let Some(sheet) = lib.cheat.get(&d.device.id) {
            let print = crate::cheat::print_sheet(
                sheet,
                Some(device_url(base, d.device.id)),
                footer.clone(),
                manualhive_ingest::cheatsheet::Paper::A4,
            );
            w.add_page(&manualhive_ingest::cheatsheet::page(&print))?;
        }
        if last_group.as_deref() != Some(location_label(d).as_str()) {
            last_group = Some(location_label(d));
            bookmarks.push(Bookmark {
                level: 0,
                title: location_label(d),
                page: index,
            });
        }
        bookmarks.push(Bookmark {
            level: 1,
            title: short(&d.device.name),
            page: index,
        });
        progress.step();
    }
    let count = w.page_count();
    let mut sink = w.finish(
        &bookmarks,
        &[
            ("Title".into(), format!("{household}: {}", plan.title)),
            ("Producer".into(), "Manual Hive".into()),
        ],
    )?;
    sink.flush()?;
    Ok(count)
}

fn essential_place(lib: &Library, e: &Essential) -> Option<String> {
    let mut parts = Vec::new();
    let path = location_path(&lib.locations, e.location_id);
    if !path.is_empty() {
        parts.push(path.join(LOCATION_SEPARATOR));
    }
    if let Some(doc_id) = e.document_id
        && let Some(doc) = lib.catalog.documents.iter().find(|d| d.id == doc_id)
    {
        match e.page_no {
            Some(p) => parts.push(format!("{} p. {p}", doc_title(doc))),
            None => parts.push(doc_title(doc)),
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The continuity kit (one page) into `out`.
pub fn write_continuity<W: Write>(
    settings: &Settings,
    base: Option<&str>,
    admins: Vec<String>,
    today: &str,
    out: W,
) -> io::Result<()> {
    let page = binder::continuity_page(&Continuity {
        household: settings.household().to_owned(),
        date_line: format!("Printed on {today}"),
        binder: settings.binder_location.clone(),
        offline_copy: settings.offline_copy_location.clone(),
        contacts: settings.contacts.clone(),
        url: base.unwrap_or_default().to_owned(),
        access: settings.access.clone(),
        admins,
        notes: settings.notes.clone(),
    });
    let mut w = PdfWriter::new(out)?;
    w.add_page(&page)?;
    let mut sink = w.finish(
        &[],
        &[
            ("Title".into(), "If the admin isn't around".into()),
            ("Producer".into(), "Manual Hive".into()),
        ],
    )?;
    sink.flush()
}

// ---------------------------------------------------------------- bundles --

/// A device's facts in `facts.json`.
#[derive(Serialize)]
struct Facts<'a> {
    id: i64,
    name: &'a str,
    location: Option<String>,
    brand: Option<&'a str>,
    model: Option<&'a str>,
    serial: Option<&'a str>,
    category: Option<&'a str>,
    device_type: Option<&'a str>,
    purchase_date: Option<&'a str>,
    seller: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<String>,
    warranty_start: Option<&'a str>,
    warranty_end: Option<&'a str>,
    warranty_notes: Option<&'a str>,
    custom_fields: serde_json::Map<String, serde_json::Value>,
    documents: Vec<String>,
    url: String,
}

#[derive(Serialize)]
struct FactsFile<'a> {
    household: &'a str,
    generated: &'a str,
    scope: String,
    prices_redacted: bool,
    devices: Vec<Facts<'a>>,
}

/// A CSV cell: quoted when needed; a leading `=`, `+`, `-` or `@` is
/// escaped so spreadsheets do not run it as a formula.
fn csv_cell(v: &str) -> String {
    let v = if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{v}")
    } else {
        v.to_owned()
    };
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

fn facts_csv(facts: &[Facts<'_>], redact: bool) -> String {
    let mut head = vec![
        "id",
        "name",
        "location",
        "brand",
        "model",
        "serial",
        "category",
        "device_type",
        "purchase_date",
        "seller",
    ];
    if !redact {
        head.push("price");
    }
    head.extend([
        "warranty_start",
        "warranty_end",
        "warranty_notes",
        "custom_fields",
        "documents",
        "url",
    ]);
    let mut out = head.join(",");
    out.push_str("\r\n");
    for f in facts {
        let o = |v: Option<&str>| v.unwrap_or("").to_owned();
        let mut row = vec![
            f.id.to_string(),
            f.name.to_owned(),
            f.location.clone().unwrap_or_default(),
            o(f.brand),
            o(f.model),
            o(f.serial),
            o(f.category),
            o(f.device_type),
            o(f.purchase_date),
            o(f.seller),
        ];
        if !redact {
            row.push(f.price.clone().unwrap_or_default());
        }
        row.extend([
            o(f.warranty_start),
            o(f.warranty_end),
            o(f.warranty_notes),
            f.custom_fields
                .iter()
                .map(|(k, v)| format!("{k}: {}", custom_value(v)))
                .collect::<Vec<_>>()
                .join("; "),
            f.documents.join("; "),
            f.url.clone(),
        ]);
        let cells: Vec<String> = row.iter().map(|c| csv_cell(c)).collect();
        out.push_str(&cells.join(","));
        out.push_str("\r\n");
    }
    out
}

/// A stored file to copy into the bundle.
struct BundleFile {
    entry: String,
    sha256: String,
    size: u64,
}

/// What goes into a bundle besides the binder: its stored files (each
/// once) and link stubs, per device folder.
fn bundle_files(
    lib: &Library,
    devices: &[&CatalogDevice],
    include_receipts: bool,
) -> (Vec<BundleFile>, Vec<(String, String)>) {
    let docs = lib.documents();
    let attachments = lib.catalog.attachments_by_device();
    let mut files = Vec::new();
    let mut stubs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_docs: HashSet<i64> = HashSet::new();
    let mut dir_names = Claimed::new();
    let mut files_in: HashMap<(&'static str, i64), Claimed> = HashMap::new();
    // (A redacted library holds no receipts at all.)
    let receipts_ok = include_receipts;
    for d in devices {
        let dir_name = dir_names.dir(&names::segment(&d.device.name, "Device", MAX_DIR_BYTES));
        let id = d.device.id;
        let mut entry = |top: &'static str, stem: &str, ext: &str| {
            let file = files_in.entry((top, id)).or_default().file(stem, ext);
            format!("{top}/{dir_name}/{file}")
        };
        for &(dv, doc_id) in &lib.catalog.links {
            if dv != d.device.id || !seen_docs.insert(doc_id) {
                continue;
            }
            let Some(doc) = docs.get(&doc_id) else {
                continue;
            };
            let top = match doc.doc_type {
                DocType::Receipt if !receipts_ok => continue,
                DocType::Receipt => "receipts",
                DocType::Warranty => "warranty-cards",
                _ => "manuals",
            };
            if doc.kind == DocKind::Paperless {
                // Kept in Paperless-ngx: no file here to hand over.
                continue;
            }
            if doc.kind == DocKind::Link {
                if let Some(html) = link_stub_html(doc, None) {
                    let stem = names::document_stem(doc.title.as_deref(), &doc_title(doc), "html");
                    stubs.push((entry(top, &stem, "html"), html));
                }
                continue;
            }
            if !seen.insert(doc.sha256.clone()) {
                continue;
            }
            let ext = names::extension(&doc.mime);
            let stem = names::document_stem(doc.title.as_deref(), &doc.original_filename, ext);
            files.push(BundleFile {
                entry: entry(top, &stem, ext),
                sha256: doc.sha256.clone(),
                size: u64::try_from(doc.size).unwrap_or(0),
            });
        }
        for a in attachments.get(&d.device.id).into_iter().flatten() {
            let top = match a.kind {
                AttachmentKind::Receipt if receipts_ok => "receipts",
                AttachmentKind::WarrantyCard if include_receipts => "warranty-cards",
                _ => continue,
            };
            if !seen.insert(a.sha256.clone()) {
                continue;
            }
            files.push(attachment_file(a, top, &mut entry));
        }
    }
    (files, stubs)
}

fn attachment_file(
    a: &Attachment,
    top: &'static str,
    entry: &mut impl FnMut(&'static str, &str, &str) -> String,
) -> BundleFile {
    let ext = names::extension(&a.mime);
    BundleFile {
        entry: entry(top, &names::document_stem(None, &a.filename, ext), ext),
        sha256: a.sha256.clone(),
        size: u64::try_from(a.size).unwrap_or(0),
    }
}

/// Roughly how many bytes a binder of `devices` needs on disk: about
/// 16 KiB of text and QR code per page (measured binders stay below that) plus 512 KiB per rendered excerpt (JPEGs at
/// [`EXCERPT_MAX_PX`] stay well below that).
pub fn binder_bytes(lib: &Library, devices: &[&CatalogDevice]) -> u64 {
    const PAGE: u64 = 16 * 1024;
    const EXCERPT: u64 = 512 * 1024;
    let excerpts: u64 = devices
        .iter()
        .map(|d| {
            let pins = lib.pins.get(&d.device.id).map_or(0, Vec::len);
            pins.min(MAX_EXCERPTS) as u64
        })
        .sum();
    let sheets = devices
        .iter()
        .filter(|d| lib.cheat.contains_key(&d.device.id))
        .count() as u64;
    let pages = 2 + devices.len() as u64 + sheets + lib.essentials.len() as u64;
    pages
        .saturating_mul(PAGE)
        .saturating_add(excerpts.saturating_mul(EXCERPT))
}

/// Roughly how many bytes a bundle needs on disk: its stored files (copied
/// uncompressed) plus its binder, twice (written first, then copied into
/// the ZIP).
pub fn bundle_bytes(lib: &Library, scope: Scope, include_receipts: bool) -> u64 {
    let devices = lib.scoped(scope);
    let (files, _) = bundle_files(lib, &devices, include_receipts);
    let stored: u64 = files.iter().map(|f| f.size).sum();
    stored.saturating_add(binder_bytes(lib, &devices).saturating_mul(2))
}

/// Options of a bundle.
pub struct BundlePlan<'a> {
    /// The public base URL (QR codes and device links).
    pub base: &'a str,
    pub scope: Scope,
    pub scope_name: String,
    pub devices: Vec<&'a CatalogDevice>,
    pub include_receipts: bool,
}

const README: &str = "\
Manual Hive handover bundle
===========================

binder.pdf       one page per device: facts, warranty, pinned pages,
                 error codes and maintenance, with a QR code to the device
facts.json       the device facts (also as facts.csv for spreadsheets)
manuals/         the manuals and other documents, one folder per device
warranty-cards/  warranty cards and warranty documents (when included)
receipts/        receipts (when included)
";

/// Writes a handover bundle ZIP into `out` (a file in `work_dir`, where
/// the binder is written first). Entries are written one after the other;
/// stored files are copied in small buffers.
pub fn write_bundle(
    lib: &Library,
    ingest: &Ingest,
    store_dir: &Path,
    work_dir: &Path,
    plan: &BundlePlan<'_>,
    out: std::fs::File,
    progress: &Progress,
) -> io::Result<()> {
    let base = plan.base;
    let (files, stubs) = bundle_files(lib, &plan.devices, plan.include_receipts);
    // Binder pages (cover, devices) + files + facts and readme.
    progress.set_total(1 + plan.devices.len() + files.len() + 3);

    let mut binder_file = tempfile::tempfile_in(work_dir)?;
    {
        let buf = io::BufWriter::new(&mut binder_file);
        write_binder(
            lib,
            ingest,
            base,
            &BinderPlan {
                title: format!("Handover: {}", plan.scope_name),
                devices: plan.devices.clone(),
                essentials: false,
            },
            buf,
            progress,
            false,
        )?;
    }
    use std::io::Seek;
    binder_file.rewind()?;

    let mut zip = ZipWriter::new(io::BufWriter::new(out));
    let deflate = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("README.txt", deflate)?;
    zip.write_all(README.as_bytes())?;
    progress.step();
    zip.start_file("binder.pdf", deflate)?;
    io::copy(&mut binder_file, &mut zip)?;
    drop(binder_file);

    let facts: Vec<Facts<'_>> = plan
        .devices
        .iter()
        .map(|d| {
            let dev = &d.device;
            let docs = lib.documents();
            Facts {
                id: dev.id,
                name: &dev.name,
                location: d.location_label(),
                brand: d.brand.as_deref(),
                model: dev.model.as_deref(),
                serial: dev.serial.as_deref(),
                category: dev.category.as_deref(),
                device_type: dev.device_type.as_deref(),
                purchase_date: dev.purchase_date.as_deref(),
                seller: dev.seller.as_deref(),
                price: dev.price_cents.map(|c| money(c, dev.currency.as_deref())),
                warranty_start: dev.warranty_start.as_deref(),
                warranty_end: dev.warranty_end.as_deref(),
                warranty_notes: dev.warranty_notes.as_deref(),
                custom_fields: dev.custom_fields.clone(),
                documents: lib
                    .catalog
                    .links
                    .iter()
                    .filter(|(dv, _)| *dv == dev.id)
                    .filter_map(|(_, id)| docs.get(id))
                    .filter(|doc| doc.doc_type != DocType::Receipt || plan.include_receipts)
                    .map(|doc| doc_title(doc))
                    .collect(),
                url: device_url(base, dev.id),
            }
        })
        .collect();
    let scope = match plan.scope {
        Scope::Location(_) => format!("location: {}", plan.scope_name),
        Scope::Device(_) => format!("device: {}", plan.scope_name),
    };
    let file = FactsFile {
        household: lib.settings.household(),
        generated: &lib.today,
        scope,
        prices_redacted: lib.redacted,
        devices: facts,
    };
    let json = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    zip.start_file("facts.json", deflate)?;
    zip.write_all(&json)?;
    drop(json);
    progress.step();
    let csv = facts_csv(&file.devices, lib.redacted);
    zip.start_file("facts.csv", deflate)?;
    zip.write_all(csv.as_bytes())?;
    progress.step();

    for (entry, html) in &stubs {
        zip.start_file(entry.as_str(), deflate)?;
        zip.write_all(html.as_bytes())?;
    }
    for f in &files {
        let Some(path) = manualhive_core::store::path_for(store_dir, &f.sha256) else {
            progress.step();
            continue;
        };
        let mut src = match std::fs::File::open(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tracing::warn!("handover bundle: stored file missing: {}", path.display());
                progress.step();
                continue;
            }
            Err(e) => return Err(e),
        };
        let size = src.metadata()?.len();
        zip.start_file(
            f.entry.as_str(),
            stored.large_file(size >= u64::from(u32::MAX)),
        )?;
        io::copy(&mut src, &mut zip)?;
        progress.step();
    }
    let mut w = zip.finish().map_err(io::Error::other)?;
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_becomes_plain_text() {
        assert_eq!(
            plain_markdown("## Water\n- Turn the **red** lever\nSee [manual](https://x.y/z) `now`"),
            "Water\n• Turn the red lever\nSee manual (https://x.y/z) now"
        );
    }

    #[test]
    fn csv_cells_are_quoted_and_defused() {
        assert_eq!(csv_cell("plain"), "plain");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_cell("-2"), "'-2");
    }

    #[test]
    fn money_and_pages() {
        assert_eq!(money(64_900, Some("EUR")), "649.00 EUR");
        assert_eq!(pages(3, 3), "p. 3");
        assert_eq!(pages(3, 5), "p. 3–5");
    }
}
