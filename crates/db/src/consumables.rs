//! Consumables and spare parts per device and the household
//! shopping list built from them (items marked "needed", checked off as
//! "bought", grouped by device).

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::devices::check_date;
use crate::warranty::max_chars;
use crate::{DbError, NOW_MS, Result, affected, found, opt_trim};

/// A consumable's state on the shopping list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shopping {
    /// To buy.
    Needed,
    /// Checked off (shown struck through until the list is cleared).
    Bought,
}

impl Shopping {
    pub const fn as_str(self) -> &'static str {
        match self {
            Shopping::Needed => "needed",
            Shopping::Bought => "bought",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Consumable {
    pub id: i64,
    pub device_id: i64,
    pub name: String,
    pub part_number: Option<String>,
    pub quantity: i64,
    /// Where to buy it (an `http(s)` link the user entered; never fetched).
    pub shop_url: Option<String>,
    /// `YYYY-MM-DD`
    pub last_replaced: Option<String>,
    /// How often it is replaced (days), optional.
    pub interval_days: Option<i64>,
    /// State on the shopping list (`None`: not on it).
    pub shopping: Option<Shopping>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Editable fields of a consumable (create and full update; the shopping
/// state is set separately).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConsumableInput {
    pub name: String,
    pub part_number: Option<String>,
    /// Defaults to 1.
    pub quantity: Option<i64>,
    pub shop_url: Option<String>,
    pub last_replaced: Option<String>,
    pub interval_days: Option<i64>,
}

pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_PART_NUMBER_CHARS: usize = 100;
pub const MAX_URL_CHARS: usize = 2000;
pub const MAX_QUANTITY: i64 = 9999;
pub const MAX_INTERVAL_DAYS: i64 = 36_500;
/// Most consumables per device.
pub const MAX_PER_DEVICE: i64 = 200;

const COLS: &str = "id, device_id, name, part_number, quantity, shop_url, last_replaced, \
                    interval_days, shopping, created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Consumable> {
    let shopping: Option<String> = r.get(8)?;
    Ok(Consumable {
        id: r.get(0)?,
        device_id: r.get(1)?,
        name: r.get(2)?,
        part_number: r.get(3)?,
        quantity: r.get(4)?,
        shop_url: r.get(5)?,
        last_replaced: r.get(6)?,
        interval_days: r.get(7)?,
        shopping: shopping.map(|s| {
            if s == "bought" {
                Shopping::Bought
            } else {
                Shopping::Needed
            }
        }),
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

/// A shop link: `http://` or `https://`, no spaces or control characters.
/// Anything else (e.g. `javascript:`) is refused, since the UI renders it
/// as a link.
fn check_url(v: Option<&str>) -> Result<Option<String>> {
    let Some(url) = opt_trim(v) else {
        return Ok(None);
    };
    max_chars(&url, "shop_url", MAX_URL_CHARS)?;
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"));
    if rest.is_none_or(|r| r.is_empty() || r.starts_with('/'))
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(DbError::Invalid(
            "shop_url must be a web address starting with http:// or https://".into(),
        ));
    }
    Ok(Some(url))
}

struct Values {
    name: String,
    part_number: Option<String>,
    quantity: i64,
    shop_url: Option<String>,
    last_replaced: Option<String>,
    interval_days: Option<i64>,
}

fn values(c: &ConsumableInput) -> Result<Values> {
    let name = crate::required(&c.name, "name")?;
    max_chars(&name, "name", MAX_NAME_CHARS)?;
    let part_number = opt_trim(c.part_number.as_deref());
    if let Some(p) = &part_number {
        max_chars(p, "part_number", MAX_PART_NUMBER_CHARS)?;
    }
    let quantity = c.quantity.unwrap_or(1);
    if !(1..=MAX_QUANTITY).contains(&quantity) {
        return Err(DbError::Invalid(format!(
            "quantity must be between 1 and {MAX_QUANTITY}"
        )));
    }
    if c.interval_days
        .is_some_and(|d| !(1..=MAX_INTERVAL_DAYS).contains(&d))
    {
        return Err(DbError::Invalid(format!(
            "interval_days must be between 1 and {MAX_INTERVAL_DAYS}"
        )));
    }
    Ok(Values {
        name,
        part_number,
        quantity,
        shop_url: check_url(c.shop_url.as_deref())?,
        last_replaced: check_date(c.last_replaced.as_deref(), "last_replaced")?,
        interval_days: c.interval_days,
    })
}

pub fn create(conn: &Connection, device_id: i64, c: &ConsumableInput) -> Result<Consumable> {
    crate::devices::get(conn, device_id)?;
    let v = values(c)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM consumables WHERE device_id = ?1",
        [device_id],
        |r| r.get(0),
    )?;
    if count >= MAX_PER_DEVICE {
        return Err(DbError::Conflict(format!(
            "a device can have at most {MAX_PER_DEVICE} consumables"
        )));
    }
    conn.execute(
        "INSERT INTO consumables (device_id, name, part_number, quantity, shop_url,
                                  last_replaced, interval_days)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            device_id,
            v.name,
            v.part_number,
            v.quantity,
            v.shop_url,
            v.last_replaced,
            v.interval_days
        ],
    )?;
    get(conn, conn.last_insert_rowid())
}

/// Replaces the editable fields (the shopping state stays).
pub fn update(conn: &Connection, id: i64, c: &ConsumableInput) -> Result<Consumable> {
    let v = values(c)?;
    affected(
        conn.execute(
            &format!(
                "UPDATE consumables SET name = ?2, part_number = ?3, quantity = ?4,
                     shop_url = ?5, last_replaced = ?6, interval_days = ?7,
                     updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                v.name,
                v.part_number,
                v.quantity,
                v.shop_url,
                v.last_replaced,
                v.interval_days
            ],
        )?,
        "consumable",
    )?;
    get(conn, id)
}

pub fn get(conn: &Connection, id: i64) -> Result<Consumable> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM consumables WHERE id = ?1"),
            [id],
            from_row,
        ),
        "consumable",
    )
}

/// A device's consumables, by name.
pub fn for_device(conn: &Connection, device_id: i64) -> Result<Vec<Consumable>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM consumables WHERE device_id = ?1 ORDER BY name COLLATE NOCASE, id"
    ))?;
    let rows = stmt.query_map([device_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM consumables WHERE id = ?1", [id])?,
        "consumable",
    )
}

/// Puts a consumable on the shopping list (`Needed`), checks it off
/// (`Bought`) or takes it off the list (`None`).
pub fn set_shopping(conn: &Connection, id: i64, state: Option<Shopping>) -> Result<Consumable> {
    affected(
        conn.execute(
            &format!(
                "UPDATE consumables SET shopping = ?2,
                     shopping_at = CASE WHEN ?2 IS NULL THEN NULL ELSE {NOW_MS} END,
                     updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![id, state.map(Shopping::as_str)],
        )?,
        "consumable",
    )?;
    get(conn, id)
}

/// The shopping list's items of one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShoppingGroup {
    pub device_id: i64,
    pub device_name: String,
    pub items: Vec<Consumable>,
}

/// Every consumable on the shopping list (needed or bought), grouped by
/// device (devices by name; items by name).
pub fn shopping_list(conn: &Connection) -> Result<Vec<ShoppingGroup>> {
    let cols = COLS
        .split(", ")
        .map(|c| format!("c.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT {cols}, d.name FROM consumables c JOIN devices d ON d.id = c.device_id
          WHERE c.shopping IS NOT NULL
          ORDER BY d.name COLLATE NOCASE, d.id, c.name COLLATE NOCASE, c.id"
    ))?;
    let rows = stmt.query_map([], |r| Ok((from_row(r)?, r.get::<_, String>(11)?)))?;
    let mut groups: Vec<ShoppingGroup> = Vec::new();
    for row in rows {
        let (item, device_name) = row?;
        match groups.last_mut() {
            Some(g) if g.device_id == item.device_id => g.items.push(item),
            _ => groups.push(ShoppingGroup {
                device_id: item.device_id,
                device_name,
                items: vec![item],
            }),
        }
    }
    Ok(groups)
}

/// Takes the checked-off (bought) items off the list. Returns how many.
pub fn clear_bought(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        &format!(
            "UPDATE consumables SET shopping = NULL, shopping_at = NULL, updated_at = {NOW_MS}
              WHERE shopping = 'bought'"
        ),
        [],
    )?)
}

/// [`clear_bought`] for the devices of these spaces only.
pub fn clear_bought_in(conn: &Connection, spaces: &[i64]) -> Result<usize> {
    Ok(conn.execute(
        &format!(
            "UPDATE consumables SET shopping = NULL, shopping_at = NULL, updated_at = {NOW_MS}
              WHERE shopping = 'bought'
                AND device_id IN (SELECT id FROM devices WHERE {})",
            crate::spaces::in_list("space_id", spaces)
        ),
        [],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{self, DeviceInput};
    use crate::spaces::DEFAULT_SPACE_ID as HOME;

    fn device(conn: &Connection, name: &str) -> i64 {
        devices::create(
            conn,
            HOME,
            &DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn item(name: &str) -> ConsumableInput {
        ConsumableInput {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn consumables_validate() {
        let conn = crate::open_in_memory().unwrap();
        let dev = device(&conn, "Coffee machine");
        let c = create(
            &conn,
            dev,
            &ConsumableInput {
                name: " Water filter ".into(),
                part_number: Some("CMF 12".into()),
                quantity: Some(2),
                shop_url: Some("https://shop.example/filter?id=1".into()),
                last_replaced: Some("2026-01-15".into()),
                interval_days: Some(60),
            },
        )
        .unwrap();
        assert_eq!(c.name, "Water filter");
        assert_eq!(c.quantity, 2);
        assert_eq!(c.shopping, None);
        assert_eq!(create(&conn, dev, &item("Descaler")).unwrap().quantity, 1);
        for bad in [
            item(" "),
            ConsumableInput {
                quantity: Some(0),
                ..item("x")
            },
            ConsumableInput {
                interval_days: Some(0),
                ..item("x")
            },
            ConsumableInput {
                last_replaced: Some("2026-13-01".into()),
                ..item("x")
            },
            ConsumableInput {
                shop_url: Some("javascript:alert(1)".into()),
                ..item("x")
            },
            ConsumableInput {
                shop_url: Some("https://".into()),
                ..item("x")
            },
            ConsumableInput {
                shop_url: Some("https://a.example/x y".into()),
                ..item("x")
            },
        ] {
            assert!(
                matches!(create(&conn, dev, &bad), Err(DbError::Invalid(_))),
                "{bad:?}"
            );
        }
        let u = update(&conn, c.id, &item("Filter")).unwrap();
        assert_eq!(u.part_number, None);
        assert_eq!(
            for_device(&conn, dev)
                .unwrap()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["Descaler", "Filter"]
        );
        delete(&conn, c.id).unwrap();
        assert!(matches!(delete(&conn, c.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn shopping_list_groups_by_device() {
        let conn = crate::open_in_memory().unwrap();
        let washer = device(&conn, "Washer");
        let coffee = device(&conn, "Coffee machine");
        let filter = create(&conn, coffee, &item("Filter")).unwrap();
        let descaler = create(&conn, coffee, &item("Descaler")).unwrap();
        let tabs = create(&conn, washer, &item("Cleaning tabs")).unwrap();
        create(&conn, washer, &item("Belt")).unwrap();
        assert!(shopping_list(&conn).unwrap().is_empty());
        for id in [filter.id, descaler.id, tabs.id] {
            set_shopping(&conn, id, Some(Shopping::Needed)).unwrap();
        }
        set_shopping(&conn, descaler.id, Some(Shopping::Bought)).unwrap();
        let list = shopping_list(&conn).unwrap();
        type Shape = Vec<(String, Vec<(String, Option<Shopping>)>)>;
        let shape: Shape = list
            .into_iter()
            .map(|g| {
                (
                    g.device_name,
                    g.items.into_iter().map(|i| (i.name, i.shopping)).collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (
                    "Coffee machine".to_owned(),
                    vec![
                        ("Descaler".to_owned(), Some(Shopping::Bought)),
                        ("Filter".to_owned(), Some(Shopping::Needed))
                    ]
                ),
                (
                    "Washer".to_owned(),
                    vec![("Cleaning tabs".to_owned(), Some(Shopping::Needed))]
                )
            ]
        );
        assert_eq!(clear_bought(&conn).unwrap(), 1);
        assert_eq!(shopping_list(&conn).unwrap()[0].items.len(), 1);
        set_shopping(&conn, filter.id, None).unwrap();
        assert_eq!(shopping_list(&conn).unwrap().len(), 1);
        assert!(matches!(
            set_shopping(&conn, 999, None),
            Err(DbError::NotFound(_))
        ));
        devices::delete(&conn, washer).unwrap();
        assert!(shopping_list(&conn).unwrap().is_empty());
    }
}
