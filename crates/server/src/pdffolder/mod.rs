//! The PDF folder: every stored manual as a plain file in one folder per
//! room and device, kept up to date in up to three places:
//!
//! * [`dav`]: served read-only over WebDAV at `/dav` (tokens of scope
//!   `webdav`; each token sees its owner's spaces);
//! * a local folder an admin names (a NAS share, a Docker mount);
//! * a WebDAV server an admin names (Nextcloud, a NAS).
//!
//! All three are off until set up. The tree holds only stored originals:
//! `<Location>/<Brand Model>/<title>.pdf`, and `Inbox/` for files that
//! belong to no device. Web links and Paperless-ngx links have no file and
//! are left out. Receipts and warranty papers are left out too unless the
//! admin includes them ([`Settings::include_receipts`]).
//!
//! The folder and the WebDAV server are written by [`sync`], which only
//! ever touches files it wrote itself. Unlike `data/library`
//! ([`crate::ownership::mirror`]) the copies are real copies, so nothing
//! done to them can reach the store.

pub mod dav;
mod local;
mod remote;
mod runtime;
pub mod sync;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use manualhive_core::{Config, DocKind, DocType};
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use manualhive_db::warranty::AttachmentKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ownership::names::{self, Claimed};
use crate::ownership::{Catalog, attachment_label, mirror, stored_attachment, stored_file};

pub use runtime::{PdfFolder, Status, TargetKind};

/// Settings key of [`Settings`].
pub const SETTINGS_KEY: &str = "pdf_folder";
/// Files that belong to no device.
const INBOX: &str = "Inbox";

/// What the admin set up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Serve the folder at `/dav`.
    pub dav_enabled: bool,
    /// Receipts and warranty papers are part of the folder.
    pub include_receipts: bool,
    /// The local folder kept up to date (`None`: none).
    pub folder: Option<String>,
    /// The WebDAV folder kept up to date (`None`: none).
    pub remote_url: Option<String>,
    pub remote_username: Option<String>,
}

pub fn load(conn: &Connection) -> manualhive_db::Result<Settings> {
    Ok(settings::get(conn, SETTINGS_KEY)?.unwrap_or_default())
}

pub fn save(conn: &Connection, s: &Settings) -> manualhive_db::Result<()> {
    settings::set(conn, SETTINGS_KEY, s)
}

/// One file of the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The stored original.
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
    pub mime: String,
    /// When it was added (ms since epoch); the content never changes.
    pub added_at: i64,
    /// The document or attachment id (for log lines).
    pub id: i64,
}

/// The folder: `/`-separated relative path → file.
pub type Plan = BTreeMap<String, Entry>;

/// The folder for `catalog`. Every path segment comes from [`names`], so no
/// name can leave the folder.
pub fn plan(catalog: &Catalog, data_dir: &Path, include_receipts: bool) -> Plan {
    let mut plan = Plan::new();
    let docs: HashMap<i64, Entry> = catalog
        .documents
        .iter()
        .filter(|d| d.kind == DocKind::File)
        .filter(|d| include_receipts || !matches!(d.doc_type, DocType::Receipt | DocType::Warranty))
        .filter_map(|d| {
            Some((
                d.id,
                Entry {
                    path: stored_file(data_dir, d)?,
                    sha256: d.sha256.clone(),
                    size: u64::try_from(d.size).unwrap_or(0),
                    mime: d.mime.clone(),
                    added_at: d.created_at,
                    id: d.id,
                },
            ))
        })
        .collect();
    let by_id: HashMap<i64, &manualhive_db::documents::Document> =
        catalog.documents.iter().map(|d| (d.id, d)).collect();
    let name = |files: &mut Claimed, id: i64| {
        let d = by_id[&id];
        let ext = names::extension(&d.mime);
        files.file(
            &names::document_stem(d.title.as_deref(), &d.original_filename, ext),
            ext,
        )
    };
    let by_device = catalog.documents_by_device();
    let papers = catalog.attachments_by_device();
    for (device, dir) in mirror::device_dirs(catalog) {
        let mut files = Claimed::new();
        for id in by_device.get(&device).into_iter().flatten() {
            if let Some(entry) = docs.get(id) {
                let file = name(&mut files, *id);
                plan.insert(format!("{dir}/{file}"), entry.clone());
            }
        }
        if !include_receipts {
            continue;
        }
        for a in papers.get(&device).into_iter().flatten() {
            if a.kind == AttachmentKind::Nameplate {
                continue;
            }
            let Some(path) = stored_attachment(data_dir, a) else {
                continue;
            };
            let ext = names::extension(&a.mime);
            let label = format!("{} - {}", attachment_label(a), a.filename);
            let file = files.file(&names::document_stem(Some(&label), &a.filename, ext), ext);
            plan.insert(
                format!("{dir}/{file}"),
                Entry {
                    path,
                    sha256: a.sha256.clone(),
                    size: u64::try_from(a.size).unwrap_or(0),
                    mime: a.mime.clone(),
                    added_at: a.created_at,
                    id: a.id,
                },
            );
        }
    }
    let linked: BTreeSet<i64> = catalog.links.iter().map(|&(_, d)| d).collect();
    let mut inbox = Claimed::new();
    for d in &catalog.documents {
        if let Some(entry) = docs.get(&d.id).filter(|_| !linked.contains(&d.id)) {
            let file = name(&mut inbox, d.id);
            plan.insert(format!("{INBOX}/{file}"), entry.clone());
        }
    }
    plan
}

/// A digest of a plan (to skip a sync when nothing changed).
fn fingerprint(plan: &Plan) -> [u8; 32] {
    let mut h = Sha256::new();
    for (path, e) in plan {
        h.update(path.as_bytes());
        h.update([0]);
        h.update(e.sha256.as_bytes());
        h.update([0]);
    }
    h.finalize().into()
}

/// Checks a folder an admin names: absolute, an existing directory, apart
/// from the data folder and from the watch folder in both directions (the
/// watch folder would import, and move away, what is written here).
pub fn validate_folder(cfg: &Config, watch: &Path, raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw.trim());
    if !p.is_absolute() {
        return Err("enter a full folder path, e.g. /mnt/nas/manuals".into());
    }
    let canon = std::fs::canonicalize(&p).map_err(|_| {
        format!(
            "{} does not exist (as the server sees it; in Docker, mount it into the container)",
            p.display()
        )
    })?;
    if !canon.is_dir() {
        return Err(format!("{} is not a folder", p.display()));
    }
    let overlaps = |other: &Path| {
        let other = std::fs::canonicalize(other).unwrap_or_else(|_| other.to_owned());
        other.starts_with(&canon) || canon.starts_with(&other)
    };
    if overlaps(&cfg.data_dir) {
        return Err("the folder must be outside Manual Hive's data folder".into());
    }
    if overlaps(watch) {
        return Err("the folder must not overlap with the watch folder".into());
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_apart_from_data_and_watch_folders() {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| {
            let p = dir.path().join(p);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let (data, watch, ok) = (at("app/data"), at("scans/in"), at("nas/manuals"));
        let cfg = Config {
            data_dir: data.clone(),
            ..Config::default()
        };
        let check = |p: &Path| validate_folder(&cfg, &watch, p.to_str().unwrap());
        assert_eq!(check(&ok).unwrap(), ok);
        for bad in [
            data.clone(),
            data.parent().unwrap().to_owned(),
            at("app/data/library"),
            watch.clone(),
            watch.parent().unwrap().to_owned(),
            at("scans/in/sub"),
            dir.path().join("missing"),
            "relative".into(),
            "/".into(),
        ] {
            assert!(check(&bad).is_err(), "{}", bad.display());
        }
        // A link into the data folder is seen through.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&data, &link).unwrap();
        assert!(check(&link).is_err());
    }
}
