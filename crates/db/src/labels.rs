//! QR/NFC sticker labels. A label's id is a short code in Crockford base32
//! (`7K2Q`; no I, L, O or U) printed on the sticker next to the QR code, which
//! encodes the household's public base URL + `/go/<id>`. A label points at a
//! device or a pinned page, or at nothing (unassigned), and it can be
//! re-pointed at any time. A sticker must never become a dead end: when
//! the pinned page it points at is deleted (directly, or because its document
//! is unlinked from the device or deleted), the label falls back to that pin's
//! device (trigger in `migrations/0003_label_pin_fallback.sql`). Only deleting
//! the device itself leaves the label unassigned.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::spaces::DEFAULT_SPACE_ID;
use crate::{DbError, NOW_MS, Result, affected, found, opt_trim};

/// The Crockford base32 alphabet: digits and letters without I, L, O and U.
pub const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Shortest and longest label id.
pub const MIN_ID_LEN: usize = 4;
pub const MAX_ID_LEN: usize = 6;
/// Longest caption in characters.
pub const MAX_CAPTION_CHARS: usize = 80;

/// Normalizes a typed or scanned code: case-insensitive, `-` and spaces
/// ignored, and the Crockford look-alikes read as digits (`O` → `0`,
/// `I`/`L` → `1`). `None` when it is not a well-formed label id.
pub fn normalize_id(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(MAX_ID_LEN);
    for c in raw.trim().chars() {
        let c = match c.to_ascii_uppercase() {
            '-' | ' ' => continue,
            'O' => '0',
            'I' | 'L' => '1',
            c if c.is_ascii() && ALPHABET.contains(&(c as u8)) => c,
            _ => return None,
        };
        if out.len() == MAX_ID_LEN {
            return None;
        }
        out.push(c);
    }
    (out.len() >= MIN_ID_LEN).then_some(out)
}

/// A random id of `len` characters.
fn random_id(len: usize) -> String {
    let mut buf = [0u8; MAX_ID_LEN];
    getrandom::fill(&mut buf[..len]).expect("OS random number generator unavailable");
    buf[..len]
        .iter()
        .map(|b| ALPHABET[usize::from(b & 31)] as char)
        .collect()
}

/// What a label points at, as stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelTarget {
    pub device_id: Option<i64>,
    /// A pinned page (`pinned_pages.id`).
    pub pin_id: Option<i64>,
}

/// A label with its target resolved for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Label {
    pub id: String,
    /// `"device"`, `"page"` or `null` (unassigned).
    pub target: Option<&'static str>,
    /// The device: the target itself, or the device the pinned page is on.
    pub device_id: Option<i64>,
    pub device_name: Option<String>,
    pub pin_id: Option<i64>,
    pub pin_title: Option<String>,
    pub document_id: Option<i64>,
    pub page_no: Option<i64>,
    /// Text printed on the sticker instead of the default (device name, plus
    /// the page title for a pinned page).
    pub caption: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// The label's space (its target's).
    pub space_id: i64,
}

impl Label {
    /// The text printed under the code: the caption, else the device name
    /// (and the pinned page's title), else nothing.
    pub fn print_caption(&self) -> String {
        if let Some(c) = &self.caption {
            return c.clone();
        }
        match (&self.device_name, &self.pin_title) {
            (Some(d), Some(p)) => format!("{d} · {p}"),
            (Some(d), None) => d.clone(),
            (None, Some(p)) => p.clone(),
            (None, None) => String::new(),
        }
    }
}

const SELECT: &str =
    "SELECT l.id, l.device_id, l.pinned_page_id, coalesce(l.device_id, p.device_id),
        d.name, p.title, p.document_id, p.page_no, l.caption, l.created_at, l.updated_at,
        l.space_id
     FROM labels l
     LEFT JOIN pinned_pages p ON p.id = l.pinned_page_id
     LEFT JOIN devices d ON d.id = coalesce(l.device_id, p.device_id)";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Label> {
    let direct: Option<i64> = r.get(1)?;
    let pin_id: Option<i64> = r.get(2)?;
    Ok(Label {
        id: r.get(0)?,
        target: if direct.is_some() {
            Some("device")
        } else if pin_id.is_some() {
            Some("page")
        } else {
            None
        },
        device_id: r.get(3)?,
        device_name: r.get(4)?,
        pin_id,
        pin_title: r.get(5)?,
        document_id: r.get(6)?,
        page_no: r.get(7)?,
        caption: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        space_id: r.get(11)?,
    })
}

fn caption(value: Option<&str>) -> Result<Option<String>> {
    let c = opt_trim(value);
    if let Some(c) = &c {
        if c.chars().count() > MAX_CAPTION_CHARS {
            return Err(DbError::Invalid(format!(
                "the caption is too long (at most {MAX_CAPTION_CHARS} characters)"
            )));
        }
        if c.chars().any(char::is_control) {
            return Err(DbError::Invalid(
                "the caption must not contain control characters".into(),
            ));
        }
    }
    Ok(c)
}

/// Checks that the target exists; at most one of device and pin. Returns
/// the target's space (`None`: no target).
pub fn check_target(conn: &Connection, t: &LabelTarget) -> Result<Option<i64>> {
    match (t.device_id, t.pin_id) {
        (Some(_), Some(_)) => Err(DbError::Invalid(
            "a label points at a device or a pinned page, not both".into(),
        )),
        (Some(d), None) => Ok(Some(crate::devices::get(conn, d)?.space_id)),
        (None, Some(p)) => {
            let pin = crate::pins::get(conn, p)?;
            Ok(Some(crate::devices::get(conn, pin.device_id)?.space_id))
        }
        (None, None) => Ok(None),
    }
}

/// Looks a label up by its normalized id.
pub fn get(conn: &Connection, id: &str) -> Result<Label> {
    found(
        conn.query_row(&format!("{SELECT} WHERE l.id = ?1"), [id], from_row),
        "label",
    )
}

/// Creates a label. With `id` (a code already printed, e.g. on a sticker whose
/// label was deleted) that code is used, else a fresh random one: 4
/// characters while they are plentiful, longer when collisions pile up.
pub fn create(
    conn: &Connection,
    id: Option<&str>,
    target: &LabelTarget,
    caption_text: Option<&str>,
) -> Result<Label> {
    create_in(conn, DEFAULT_SPACE_ID, id, target, caption_text)
}

/// [`create`] in `space` (an unassigned label's space; a label with a
/// target is in the target's space).
pub fn create_in(
    conn: &Connection,
    space: i64,
    id: Option<&str>,
    target: &LabelTarget,
    caption_text: Option<&str>,
) -> Result<Label> {
    let space = check_target(conn, target)?.unwrap_or(space);
    let caption = caption(caption_text)?;
    let insert = |id: &str| {
        conn.execute(
            "INSERT INTO labels (id, space_id, device_id, pinned_page_id, caption)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (id) DO NOTHING",
            (id, space, target.device_id, target.pin_id, &caption),
        )
    };
    let id = match id {
        Some(raw) => {
            let id = normalize_id(raw).ok_or_else(|| {
                DbError::Invalid(format!(
                    "a label code has {MIN_ID_LEN} to {MAX_ID_LEN} characters of \
                     0-9 and A-Z without I, L, O and U"
                ))
            })?;
            if insert(&id)? == 0 {
                return Err(DbError::Conflict(format!("label {id} already exists")));
            }
            id
        }
        None => {
            let mut made = None;
            'outer: for len in MIN_ID_LEN..=MAX_ID_LEN {
                for _ in 0..16 {
                    let id = random_id(len);
                    if insert(&id)? == 1 {
                        made = Some(id);
                        break 'outer;
                    }
                }
            }
            made.ok_or_else(|| DbError::Conflict("no free label code found".into()))?
        }
    };
    get(conn, &id)
}

/// Re-points a label (both target fields `None`: unassigns it) and sets its
/// caption (`None` or empty: the default).
pub fn update(
    conn: &Connection,
    id: &str,
    target: &LabelTarget,
    caption_text: Option<&str>,
) -> Result<Label> {
    let space = check_target(conn, target)?;
    let caption = caption(caption_text)?;
    affected(
        conn.execute(
            &format!(
                "UPDATE labels SET device_id = ?2, pinned_page_id = ?3, caption = ?4,
                 space_id = coalesce(?5, space_id), updated_at = {NOW_MS} WHERE id = ?1"
            ),
            (id, target.device_id, target.pin_id, &caption, space),
        )?,
        "label",
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: &str) -> Result<()> {
    affected(
        conn.execute("DELETE FROM labels WHERE id = ?1", [id])?,
        "label",
    )
}

/// All labels, newest first.
pub fn list(conn: &Connection) -> Result<Vec<Label>> {
    let mut stmt = conn.prepare(&format!("{SELECT} ORDER BY l.created_at DESC, l.id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Labels pointing at a device or one of its pinned pages, oldest first.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Label>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE coalesce(l.device_id, p.device_id) = ?1 ORDER BY l.created_at, l.id"
    ))?;
    let rows = stmt.query_map([device_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{self, DeviceInput};

    fn device(conn: &Connection, name: &str) -> i64 {
        devices::create(
            conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    #[test]
    fn normalizes_codes() {
        assert_eq!(normalize_id("7k2q").as_deref(), Some("7K2Q"));
        assert_eq!(normalize_id(" 7K-2Q ").as_deref(), Some("7K2Q"));
        assert_eq!(normalize_id("oil1").as_deref(), Some("0111"));
        assert_eq!(normalize_id("ABCDEF").as_deref(), Some("ABCDEF"));
        for bad in ["", "7K2", "ABCDEFG", "7K2U", "7K2Q!", "7K2Ö", "../x"] {
            assert_eq!(normalize_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn generated_ids_are_unique_and_unambiguous() {
        let conn = crate::open_in_memory().unwrap();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..500 {
            let l = create(&conn, None, &LabelTarget::default(), None).unwrap();
            assert!((MIN_ID_LEN..=MAX_ID_LEN).contains(&l.id.len()));
            assert!(
                l.id.bytes().all(|b| ALPHABET.contains(&b)),
                "{} has an ambiguous character",
                l.id
            );
            assert!(!l.id.contains(['I', 'L', 'O', 'U']));
            assert_eq!(normalize_id(&l.id).as_deref(), Some(l.id.as_str()));
            assert!(seen.insert(l.id.clone()), "duplicate {}", l.id);
        }
        assert_eq!(list(&conn).unwrap().len(), 500);
        // The schema refuses ambiguous ids even when written directly.
        assert!(
            conn.execute("INSERT INTO labels (id, space_id) VALUES ('7KLQ', 1)", [])
                .is_err()
        );
    }

    #[test]
    fn targets_repoint_and_device_deletion_unassigns() {
        let conn = crate::open_in_memory().unwrap();
        let dw = device(&conn, "Dishwasher");
        let oven = device(&conn, "Oven");
        let l = create(
            &conn,
            None,
            &LabelTarget {
                device_id: Some(dw),
                pin_id: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(l.target, Some("device"));
        assert_eq!(l.device_name.as_deref(), Some("Dishwasher"));
        assert_eq!(l.print_caption(), "Dishwasher");

        // A chosen code; taken codes conflict; both targets at once is invalid.
        let mine = create(
            &conn,
            Some("ab-cd"),
            &LabelTarget::default(),
            Some(" Fuse box "),
        )
        .unwrap();
        assert_eq!(mine.id, "ABCD");
        assert_eq!(mine.print_caption(), "Fuse box");
        assert!(matches!(
            create(&conn, Some("abcd"), &LabelTarget::default(), None),
            Err(DbError::Conflict(_))
        ));
        assert!(matches!(
            create(&conn, Some("abcu"), &LabelTarget::default(), None),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            create(
                &conn,
                None,
                &LabelTarget {
                    device_id: Some(dw),
                    pin_id: Some(1)
                },
                None
            ),
            Err(DbError::Invalid(_))
        ));
        assert!(matches!(
            create(
                &conn,
                None,
                &LabelTarget {
                    device_id: Some(999),
                    pin_id: None
                },
                None
            ),
            Err(DbError::NotFound(_))
        ));

        // Re-point.
        let moved = update(
            &conn,
            &l.id,
            &LabelTarget {
                device_id: Some(oven),
                pin_id: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(moved.device_id, Some(oven));
        assert_eq!(for_device(&conn, oven).unwrap().len(), 1);
        assert!(for_device(&conn, dw).unwrap().is_empty());

        // Deleting the device leaves the label unassigned (re-pointable).
        devices::delete(&conn, oven).unwrap();
        let orphan = get(&conn, &l.id).unwrap();
        assert_eq!(orphan.target, None);
        assert_eq!(orphan.device_id, None);
        assert_eq!(orphan.print_caption(), "");

        delete(&conn, &l.id).unwrap();
        assert!(matches!(get(&conn, &l.id), Err(DbError::NotFound(_))));
        assert!(matches!(delete(&conn, &l.id), Err(DbError::NotFound(_))));
    }

    /// A device with a 3-page linked document and `n` pins on it.
    fn pinned(conn: &Connection, name: &str, sha: char, n: i64) -> (i64, i64, Vec<i64>) {
        let dev = device(conn, name);
        let (doc, _) = crate::documents::insert_or_get(
            conn,
            &crate::documents::NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: sha.to_string().repeat(64),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: "m.pdf".into(),
                title: None,
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        crate::documents::set_pdf_info(conn, doc.id, 3, None).unwrap();
        crate::documents::link(conn, dev, doc.id).unwrap();
        let pins = (1..=n)
            .map(|p| {
                crate::pins::create(
                    conn,
                    dev,
                    &crate::pins::PinInput {
                        document_id: doc.id,
                        page_no: p,
                        title: format!("Page {p}"),
                    },
                    None,
                )
                .unwrap()
                .id
            })
            .collect();
        (dev, doc.id, pins)
    }

    fn on_pin(conn: &Connection, pin: i64) -> String {
        let target = LabelTarget {
            device_id: None,
            pin_id: Some(pin),
        };
        let l = create(conn, None, &target, None).unwrap();
        assert_eq!(l.target, Some("page"));
        l.id
    }

    fn assert_on_device(conn: &Connection, id: &str, dev: i64, name: &str) {
        let l = get(conn, id).unwrap();
        assert_eq!(l.target, Some("device"), "{id}");
        assert_eq!((l.device_id, l.pin_id), (Some(dev), None), "{id}");
        assert_eq!((l.document_id, l.page_no), (None, None), "{id}");
        assert_eq!(l.print_caption(), name);
    }

    #[test]
    fn page_labels_fall_back_to_the_device_when_the_pin_goes() {
        let conn = crate::open_in_memory().unwrap();

        // The pin is deleted.
        let (dw, _, pins) = pinned(&conn, "Dishwasher", 'a', 2);
        let a = on_pin(&conn, pins[0]);
        let b = on_pin(&conn, pins[1]);
        let before = get(&conn, &a).unwrap().updated_at;
        crate::pins::delete(&conn, pins[0]).unwrap();
        assert_on_device(&conn, &a, dw, "Dishwasher");
        assert!(get(&conn, &a).unwrap().updated_at >= before);
        assert_eq!(
            get(&conn, &b).unwrap().target,
            Some("page"),
            "other pins stay"
        );

        // The document is unlinked from the device (deletes its pins).
        assert!(crate::documents::unlink(&conn, dw, pinned_doc(&conn, pins[1])).unwrap());
        assert_on_device(&conn, &b, dw, "Dishwasher");

        // The document is deleted.
        let (oven, oven_doc, oven_pins) = pinned(&conn, "Oven", 'b', 1);
        let c = on_pin(&conn, oven_pins[0]);
        crate::documents::delete(&conn, oven_doc).unwrap();
        assert_on_device(&conn, &c, oven, "Oven");

        // The device is deleted: its pins go with it, and labels on them (and
        // on the device) are unassigned, ready to be re-pointed.
        let (dryer, _, dryer_pins) = pinned(&conn, "Dryer", 'c', 1);
        let d = on_pin(&conn, dryer_pins[0]);
        crate::devices::delete(&conn, dryer).unwrap();
        let gone = get(&conn, &d).unwrap();
        assert_eq!(
            (gone.target, gone.device_id, gone.pin_id),
            (None, None, None)
        );
        crate::devices::delete(&conn, dw).unwrap();
        for id in [&a, &b] {
            assert_eq!(get(&conn, id).unwrap().target, None);
        }
        assert_on_device(&conn, &c, oven, "Oven");
        let fk: Vec<String> = conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(fk.is_empty(), "{fk:?}");
    }

    fn pinned_doc(conn: &Connection, pin: i64) -> i64 {
        crate::pins::get(conn, pin).unwrap().document_id
    }
}
