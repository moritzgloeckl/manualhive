//! The Homebox REST API (`/api/v1`):
//!
//! - `POST /api/v1/users/login` `{username, password, stayLoggedIn}` →
//!   `{token: "Bearer …", expiresAt, attachmentToken}`; the token goes into
//!   `Authorization` as is. An admin may store an API token instead of the
//!   password; it is then sent without signing in;
//! - `GET /api/v1/items?q=…&page=…&pageSize=…` →
//!   `{page, pageSize, total, items: [ItemSummary]}` (`id`, `name`,
//!   `description`, `location {id, name}`, `purchasePrice`, `archived`, …);
//! - `GET /api/v1/items/{id}` → the item with `manufacturer`,
//!   `modelNumber`, `serialNumber`, `purchaseTime`, `purchaseFrom`,
//!   `purchasePrice`, `warrantyExpires`, `warrantyDetails`, `location` and
//!   `attachments: [{id, type, title | document.title, mimeType}]`;
//! - `GET /api/v1/groups` → `{currency}` (prices carry no currency);
//! - `GET /api/v1/items/{id}/attachments/{attachment}`: the file.

use manualhive_core::DocType;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Ctx, Error, Server, text};
use crate::fetch::Fetched;

/// Items per page.
pub const PAGE_SIZE: u32 = 50;

/// How requests are authorised.
#[derive(Clone)]
pub enum Credentials {
    /// An API token (sent as `Authorization`, with `Bearer ` added when it
    /// has no scheme).
    Token(String),
    /// Signed in for each operation.
    Password { username: String, password: String },
}

/// A signed-in session: the `Authorization` value.
pub struct Session {
    header: String,
}

impl Session {
    fn headers(&self) -> Vec<(&'static str, String)> {
        vec![("Authorization", self.header.clone())]
    }
}

fn bearer(token: &str) -> String {
    let t = token.trim();
    if t.contains(' ') {
        t.to_owned()
    } else {
        format!("Bearer {t}")
    }
}

/// Signs in (or uses the stored token). `srv.secret` is the token or the
/// password, scrubbed from every message.
pub async fn sign_in(ctx: &Ctx, srv: &Server, creds: &Credentials) -> Result<Session, Error> {
    match creds {
        Credentials::Token(t) => Ok(Session { header: bearer(t) }),
        Credentials::Password { username, password } => {
            let url = srv.url("/api/v1/users/login", &[])?;
            let body = json!({
                "username": username,
                "password": password,
                "stayLoggedIn": false,
            });
            let v = super::json(ctx, srv, url, Vec::new(), Some(body)).await?;
            let token = text(&v, "token")
                .ok_or_else(|| Error::Upstream("Homebox did not return a token".into()))?;
            Ok(Session {
                header: bearer(&token),
            })
        }
    }
}

/// A Homebox item as listed.
#[derive(Debug, Clone, Serialize)]
pub struct ItemSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub location: Option<String>,
    /// Whether a device was already created from it.
    pub device_id: Option<i64>,
    pub archived: bool,
}

/// One page of items.
#[derive(Debug, Clone, Serialize)]
pub struct ItemPage {
    pub total: u64,
    pub page: u32,
    pub has_more: bool,
    pub items: Vec<ItemSummary>,
}

/// Lists items (filtered by `q`).
pub async fn items(
    ctx: &Ctx,
    srv: &Server,
    session: &Session,
    q: &str,
    page: u32,
) -> Result<ItemPage, Error> {
    let page = page.max(1);
    let mut query = vec![
        ("page", page.to_string()),
        ("pageSize", PAGE_SIZE.to_string()),
    ];
    if !q.trim().is_empty() {
        query.push(("q", q.trim().to_owned()));
    }
    let url = srv.url("/api/v1/items", &query)?;
    let v = super::json(ctx, srv, url, session.headers(), None).await?;
    let list = v
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Upstream("unexpected answer from Homebox".into()))?;
    let items: Vec<ItemSummary> = list
        .iter()
        .filter_map(|i| {
            Some(ItemSummary {
                id: valid_id(&text(i, "id")?)?,
                name: text(i, "name")?,
                description: text(i, "description"),
                location: i.get("location").and_then(|l| text(l, "name")),
                device_id: None,
                archived: i.get("archived").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect();
    let total = v.get("total").and_then(Value::as_u64).unwrap_or(0);
    Ok(ItemPage {
        has_more: u64::from(page) * u64::from(PAGE_SIZE) < total,
        total,
        page,
        items,
    })
}

/// An item id as Homebox makes them (a UUID; anything path-safe up to 100
/// characters is accepted).
pub fn valid_id(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| s.to_owned())
}

/// An attachment of an item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    /// Homebox's type: `photo`, `manual`, `warranty`, `receipt`,
    /// `attachment`.
    pub kind: String,
    pub title: String,
    pub mime_type: Option<String>,
    /// The Manual Hive document type it would become.
    pub doc_type: DocType,
}

/// The device a Homebox item maps to (a draft the user confirms).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceDraft {
    pub homebox_id: String,
    pub homebox_url: String,
    pub name: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub purchase_date: Option<String>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub seller: Option<String>,
    pub warranty_end: Option<String>,
    pub warranty_notes: Option<String>,
    /// Homebox's location name.
    pub location: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

/// The document type of a Homebox attachment type; photos are not
/// documents (`None`).
pub fn attachment_doc_type(kind: &str) -> Option<DocType> {
    match kind.to_ascii_lowercase().as_str() {
        "photo" | "thumbnail" => None,
        "manual" => Some(DocType::Manual),
        "warranty" => Some(DocType::Warranty),
        "receipt" => Some(DocType::Receipt),
        _ => Some(DocType::Other),
    }
}

/// A price in cents from Homebox's decimal number (or numeric string).
fn cents(v: &Value) -> Option<i64> {
    let f = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().replace(',', ".").parse().ok()?,
        _ => return None,
    };
    (f.is_finite() && f > 0.0 && f < 1e12).then(|| (f * 100.0).round() as i64)
}

/// The item's page in the Homebox web app.
pub fn item_url(srv: &Server, id: &str) -> String {
    format!("{}/item/{id}", srv.base.as_str().trim_end_matches('/'))
}

/// Maps an item (`GET /api/v1/items/{id}`) to a device draft.
pub fn draft(srv: &Server, item: &Value, currency: Option<&str>) -> Option<DeviceDraft> {
    let id = valid_id(&text(item, "id")?)?;
    let cut = |s: Option<String>, n: usize| s.map(|s| s.chars().take(n).collect::<String>());
    let attachments = item
        .get("attachments")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let kind = text(a, "type").unwrap_or_else(|| "attachment".into());
                    let doc_type = attachment_doc_type(&kind)?;
                    let title = text(a, "title")
                        .or_else(|| a.get("document").and_then(|d| text(d, "title")))
                        .unwrap_or_else(|| kind.clone());
                    Some(Attachment {
                        id: valid_id(&text(a, "id")?)?,
                        kind,
                        title: title.chars().take(200).collect(),
                        mime_type: text(a, "mimeType"),
                        doc_type,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let price_cents = item.get("purchasePrice").and_then(cents);
    Some(DeviceDraft {
        homebox_url: item_url(srv, &id),
        homebox_id: id,
        name: cut(text(item, "name"), 200)?,
        brand: cut(text(item, "manufacturer"), 200),
        model: cut(text(item, "modelNumber"), 200),
        serial: cut(text(item, "serialNumber"), 200),
        purchase_date: super::date(item, "purchaseTime"),
        price_cents,
        currency: price_cents
            .and(currency)
            .map(str::trim)
            .filter(|c| c.len() == 3 && c.chars().all(|ch| ch.is_ascii_alphabetic()))
            .map(str::to_uppercase),
        seller: cut(text(item, "purchaseFrom"), 200),
        warranty_end: if item
            .get("lifetimeWarranty")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            None
        } else {
            super::date(item, "warrantyExpires")
        },
        warranty_notes: cut(text(item, "warrantyDetails"), 2000),
        location: item
            .get("location")
            .and_then(|l| text(l, "name"))
            .map(|n| n.chars().take(200).collect()),
        attachments,
    })
}

/// One item.
pub async fn item(ctx: &Ctx, srv: &Server, session: &Session, id: &str) -> Result<Value, Error> {
    let id = valid_id(id).ok_or_else(|| Error::Upstream("invalid Homebox item id".into()))?;
    let url = srv.url(&format!("/api/v1/items/{id}"), &[])?;
    super::json(ctx, srv, url, session.headers(), None).await
}

/// The group's currency (`None` when Homebox does not say).
pub async fn currency(ctx: &Ctx, srv: &Server, session: &Session) -> Option<String> {
    let url = srv.url("/api/v1/groups", &[]).ok()?;
    let v = super::json(ctx, srv, url, session.headers(), None)
        .await
        .ok()?;
    text(&v, "currency")
}

/// Downloads an attachment.
pub async fn attachment(
    ctx: &Ctx,
    srv: &Server,
    session: &Session,
    item: &str,
    attachment: &str,
) -> Result<Fetched, Error> {
    let (Some(item), Some(att)) = (valid_id(item), valid_id(attachment)) else {
        return Err(Error::Upstream("invalid Homebox attachment".into()));
    };
    let url = srv.url(&format!("/api/v1/items/{item}/attachments/{att}"), &[])?;
    super::download(ctx, srv, url, &session.headers(), super::IMPORT_TIMEOUT).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_becomes_a_draft() {
        let srv = Server::new("http://homebox.lan:7745", "pw".into()).unwrap();
        let item = json!({
            "id": "7f1c2a9e-1111-4c4c-9e9e-123456789abc",
            "name": "Dishwasher",
            "manufacturer": "Bosch",
            "modelNumber": "SMV4HCX48E",
            "serialNumber": "FD 1234",
            "purchaseTime": "2023-05-02T00:00:00Z",
            "purchaseFrom": "Elektro Markt",
            "purchasePrice": 499.99,
            "warrantyExpires": "0001-01-01T00:00:00Z",
            "lifetimeWarranty": false,
            "location": {"id": "l1", "name": "Kitchen"},
            "attachments": [
                {"id": "a1", "type": "receipt", "primary": false, "title": "Receipt.pdf", "mimeType": "application/pdf"},
                {"id": "a2", "type": "photo", "primary": true, "title": "front.jpg"},
                {"id": "a3", "type": "manual", "document": {"id": "d3", "title": "Manual.pdf"}}
            ]
        });
        let d = draft(&srv, &item, Some("eur")).unwrap();
        assert_eq!(d.name, "Dishwasher");
        assert_eq!(d.brand.as_deref(), Some("Bosch"));
        assert_eq!(d.price_cents, Some(49_999));
        assert_eq!(d.currency.as_deref(), Some("EUR"));
        assert_eq!(d.purchase_date.as_deref(), Some("2023-05-02"));
        assert_eq!(d.warranty_end, None);
        assert_eq!(d.location.as_deref(), Some("Kitchen"));
        assert_eq!(
            d.homebox_url,
            "http://homebox.lan:7745/item/7f1c2a9e-1111-4c4c-9e9e-123456789abc"
        );
        let kinds: Vec<_> = d
            .attachments
            .iter()
            .map(|a| (a.id.as_str(), a.doc_type))
            .collect();
        assert_eq!(
            kinds,
            vec![("a1", DocType::Receipt), ("a3", DocType::Manual)]
        );
        assert_eq!(d.attachments[1].title, "Manual.pdf");
        assert_eq!(bearer("abc"), "Bearer abc");
        assert_eq!(bearer("Bearer abc"), "Bearer abc");
        assert_eq!(valid_id("../x"), None);
    }
}
