//! Ownership: the readable mirror (`data/library`), the open-anywhere
//! static export (`data/export`) and backup/restore ZIPs.
//!
//! All three are derived from SQLite and the content-addressed store; none
//! of them is read back by the server (except a backup by `restore`).

pub mod backup;
pub mod export;
pub mod mirror;
pub mod names;
mod runtime;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use manualhive_db::devices::Device;
use manualhive_db::documents::Document;
use manualhive_db::labels::Label;
use manualhive_db::locations::Location;
use manualhive_db::rusqlite::Connection;
use manualhive_db::warranty::Attachment;
use manualhive_db::{brands, devices, documents, labels, locations, warranty};

pub use runtime::{ExportStatus, LAST_EXPORT_KEY, Ownership};

/// Separator between nested location names in one display string.
pub const LOCATION_SEPARATOR: &str = " › ";

/// A consistent snapshot of the library (one read transaction).
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub devices: Vec<CatalogDevice>,
    pub documents: Vec<Document>,
    /// `(device_id, document_id)` in display order per device.
    pub links: Vec<(i64, i64)>,
    /// Receipts and warranty cards, by id.
    pub attachments: Vec<Attachment>,
}

/// A device with its brand and location names resolved.
#[derive(Debug, Clone)]
pub struct CatalogDevice {
    pub device: Device,
    pub brand: Option<String>,
    /// Location names from the top level down (empty: no location).
    pub location: Vec<String>,
    /// Sticker codes pointing at the device or one of its pinned pages.
    pub labels: Vec<String>,
}

impl CatalogDevice {
    /// "Brand Model", else the device name.
    pub fn brand_model(&self) -> String {
        let parts: Vec<&str> = [self.brand.as_deref(), self.device.model.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            self.device.name.clone()
        } else {
            parts.join(" ")
        }
    }

    /// The location path as one string ("Basement › Boiler room").
    pub fn location_label(&self) -> Option<String> {
        (!self.location.is_empty()).then(|| self.location.join(LOCATION_SEPARATOR))
    }
}

impl Catalog {
    /// Reads the catalog; `conn` should be inside a transaction when the
    /// result must be consistent with other reads.
    pub fn load(conn: &Connection) -> manualhive_db::Result<Catalog> {
        let locs: HashMap<i64, Location> = locations::all(conn)?
            .into_iter()
            .map(|l| (l.id, l))
            .collect();
        let brand_names: HashMap<i64, String> = brands::list(conn)?
            .into_iter()
            .map(|b| (b.id, b.name))
            .collect();
        let mut label_codes: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        let mut all_labels: Vec<Label> = labels::list(conn)?;
        all_labels.sort_by(|a, b| a.id.cmp(&b.id));
        for l in all_labels {
            if let Some(d) = l.device_id {
                label_codes.entry(d).or_default().push(l.id);
            }
        }
        let devices = devices::all(conn)?
            .into_iter()
            .map(|d| CatalogDevice {
                brand: d.brand_id.and_then(|b| brand_names.get(&b).cloned()),
                location: location_path(&locs, d.location_id),
                labels: label_codes.remove(&d.id).unwrap_or_default(),
                device: d,
            })
            .collect();
        Ok(Catalog {
            devices,
            documents: documents::all(conn)?,
            links: documents::all_links(conn)?,
            attachments: warranty::all_attachments(conn)?,
        })
    }

    /// Keeps only what lives in `spaces`: a handover binder made by
    /// a member of some spaces never shows another space's devices.
    pub fn retain_spaces(&mut self, spaces: &[i64]) {
        self.devices.retain(|d| spaces.contains(&d.device.space_id));
        self.documents.retain(|d| spaces.contains(&d.space_id));
        let devices: std::collections::HashSet<i64> =
            self.devices.iter().map(|d| d.device.id).collect();
        let documents: std::collections::HashSet<i64> =
            self.documents.iter().map(|d| d.id).collect();
        self.links
            .retain(|(dev, doc)| devices.contains(dev) && documents.contains(doc));
        self.attachments.retain(|a| devices.contains(&a.device_id));
    }

    /// Document ids linked to each device (display order).
    pub fn documents_by_device(&self) -> HashMap<i64, Vec<i64>> {
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for &(dev, doc) in &self.links {
            map.entry(dev).or_default().push(doc);
        }
        map
    }

    /// Each device's attachments (nameplate photos, receipts, then
    /// warranty cards, oldest first).
    pub fn attachments_by_device(&self) -> HashMap<i64, Vec<&Attachment>> {
        let mut map: HashMap<i64, Vec<&Attachment>> = HashMap::new();
        for a in &self.attachments {
            map.entry(a.device_id).or_default().push(a);
        }
        for list in map.values_mut() {
            list.sort_by_key(|a| {
                let order = match a.kind {
                    warranty::AttachmentKind::Nameplate => 0,
                    warranty::AttachmentKind::Receipt => 1,
                    warranty::AttachmentKind::WarrantyCard => 2,
                };
                (order, a.created_at, a.id)
            });
        }
        map
    }

    /// Device ids each document is linked to.
    pub fn devices_by_document(&self) -> HashMap<i64, Vec<i64>> {
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for &(dev, doc) in &self.links {
            map.entry(doc).or_default().push(dev);
        }
        map
    }
}

/// Names from the top-level location down to `id` (a parent cycle, which
/// the API prevents, is cut where it repeats).
pub(crate) fn location_path(locs: &HashMap<i64, Location>, id: Option<i64>) -> Vec<String> {
    let mut path = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = id;
    while let Some(id) = cur {
        let Some(l) = locs.get(&id) else { break };
        if !seen.insert(id) {
            break;
        }
        path.push(l.name.clone());
        cur = l.parent_id;
    }
    path.reverse();
    path
}

/// How [`link_or_copy`] placed a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    Linked,
    Copied,
}

/// Places `src` at `dest` (which must not exist) as a hard link, or as a
/// copy when the file system cannot link (another device, FAT, some network
/// shares).
pub fn link_or_copy(src: &Path, dest: &Path) -> io::Result<Placed> {
    match std::fs::hard_link(src, dest) {
        Ok(()) => Ok(Placed::Linked),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        Err(_) => {
            std::fs::copy(src, dest)?;
            Ok(Placed::Copied)
        }
    }
}

/// The stored original of a document (`None` for an invalid hash).
pub fn stored_file(data_dir: &Path, doc: &Document) -> Option<PathBuf> {
    manualhive_core::store::path_for(
        &data_dir.join(manualhive_core::config::STORE_DIR),
        &doc.sha256,
    )
}

/// The stored file of an attachment (`None` for an invalid hash).
pub fn stored_attachment(data_dir: &Path, a: &Attachment) -> Option<PathBuf> {
    manualhive_core::store::path_for(
        &data_dir.join(manualhive_core::config::STORE_DIR),
        &a.sha256,
    )
}

/// The stored snapshot of a link document (`None` without one or for an
/// invalid hash).
pub fn stored_snapshot(data_dir: &Path, doc: &Document) -> Option<PathBuf> {
    let sha = &doc.link.as_ref()?.snapshot.as_ref()?.sha256;
    manualhive_core::store::path_for(&data_dir.join(manualhive_core::config::STORE_DIR), sha)
}

/// The readable mirror and the export represent a link document as
/// a small, script-free HTML page that opens anywhere: the title, the link,
/// each timestamp as a deep link, the notes and, when there is one, a link
/// to the saved copy (`saved_copy`, a relative file name). `None` for file
/// documents.
pub fn link_stub_html(doc: &Document, saved_copy: Option<&str>) -> Option<String> {
    use std::fmt::Write as _;
    let link = doc.link.as_ref()?;
    let h = names::html;
    let title = doc
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(&link.url);
    let kind = if doc.doc_type == manualhive_core::DocType::Video {
        "Video"
    } else {
        "Web manual"
    };
    let mut s = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{t}</title>\n</head>\n<body style=\"font-family: sans-serif; max-width: 40rem; margin: 2rem auto; padding: 0 1rem\">\n\
         <h1>{t}</h1>\n<p>{kind}: <a href=\"{u}\">{u}</a></p>\n",
        t = h(title),
        u = h(&link.url),
    );
    if !link.timestamps.is_empty() {
        s.push_str("<h2>Timestamps</h2>\n<ul>\n");
        for ts in &link.timestamps {
            let _ = writeln!(
                s,
                "<li><a href=\"{}\">{}</a> {}</li>",
                h(&ts.url),
                h(&ts.time),
                h(&ts.label)
            );
        }
        s.push_str("</ul>\n");
    }
    if !link.notes.trim().is_empty() {
        let _ = writeln!(
            s,
            "<h2>Notes</h2>\n<p style=\"white-space: pre-wrap\">{}</p>",
            h(link.notes.trim())
        );
    }
    if let Some(copy) = saved_copy {
        let _ = writeln!(
            s,
            "<p><a href=\"{}\">Saved copy of the page</a></p>",
            h(&names::url_segment(copy))
        );
    }
    s.push_str("<p><small>Saved in Manual Hive.</small></p>\n</body>\n</html>\n");
    Some(s)
}

/// "Receipt" / "Warranty card" / "Nameplate photo".
pub fn attachment_label(a: &Attachment) -> &'static str {
    match a.kind {
        warranty::AttachmentKind::Receipt => "Receipt",
        warranty::AttachmentKind::WarrantyCard => "Warranty card",
        warranty::AttachmentKind::Nameplate => "Nameplate photo",
    }
}

/// Writes `bytes` to `path` through a temporary file in the same directory
/// and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent"))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".mh-tmp-")
        .tempfile_in(dir)?;
    io::Write::write_all(&mut tmp, bytes)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Takes an exclusive lock file (`<data>/tmp/<name>.lock`), so two
/// processes (the server and a CLI command) never rebuild the same tree at
/// once. `Err(WouldBlock)` when it is held.
pub fn lock_file(data_dir: &Path, name: &str) -> io::Result<std::fs::File> {
    let dir = data_dir.join(manualhive_core::config::TMP_DIR);
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{name}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("another process is already writing the {name}"),
        )),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}
