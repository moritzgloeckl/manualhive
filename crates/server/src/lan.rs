//! LAN-trusted reader mode: read-only access without signing in for
//! requests from the home network.
//!
//! Off by default; an admin turns it on and lists the address ranges of the
//! home network (`PUT /api/settings/lan-reader`). A request is then served
//! as the *virtual reader* (role reader, user id 0, [`AuthVia::Lan`]) when
//! all of these hold:
//!
//! 1. it carries no credentials at all (no `Authorization` header and no
//!    valid session: a signed-in person is always themselves);
//! 2. it is a `GET`/`HEAD` of a route in the explicit allow-list
//!    [`LAN_READS`] ([`route_allows`]). Nothing editor- or admin-level and
//!    no mutation ever qualifies, so CSRF is unaffected: the CSRF guard
//!    only concerns unsafe methods, which always need a real sign-in;
//! 3. the client address is known and in one of the configured ranges
//!    (IPv4-mapped IPv6 peers count as IPv4). It is judged strictly
//!    ([`lan_client`]): the TCP peer when that sent no forwarding header at
//!    all, else — only when the peer is a trusted proxy
//!    (`MANUALHIVE_TRUSTED_PROXIES`) — the nearest untrusted
//!    `X-Forwarded-For` hop; anything ambiguous is refused;
//! 4. the `Host` it was sent to is a home-network name ([`host_allowed`]):
//!    an IP literal, a single-label name, a `.local`/`.lan`/`.home`/
//!    `.home.arpa`/`.internal`/`.localdomain` name, `localhost`, the public
//!    base URL's host or a host the admin listed. This defeats DNS
//!    rebinding: a web page on `evil.example` that re-points its own name
//!    at the server's LAN address would otherwise read the library through
//!    the visitor's browser, because no cookie is needed;
//! 5. it is not cross-site (`Sec-Fetch-Site`, `Origin`).
//!
//! What is served is redacted: no receipts, no warranty
//! papers and no purchase prices reach the home network ([`hidden_for`] at
//! the source, [`mark`] on every response).
//!
//! Ranges must be home-network ranges ([`check_range`]): `/0` is refused,
//! IPv4 ranges must lie inside RFC 1918, CGNAT (100.64.0.0/10, e.g.
//! Tailscale), link-local or loopback space, and IPv6 ranges inside ULA
//! (fc00::/7), link-local or loopback space — or, for a public IPv6 prefix
//! (home LANs often use global addresses), be /48 or narrower, which is
//! accepted with a warning.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::{MatchedPath, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use manualhive_core::config::IpNet;
use manualhive_core::domain::{DocType, Role};
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use manualhive_db::users::User;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;
use crate::api::{ApiError, db};
use crate::auth::{AuthVia, CurrentUser};

/// Settings key of [`LanSettings`].
pub const SETTINGS_KEY: &str = "lan_reader";
/// Username of the virtual reader (not a real account; id 0).
pub const VIRTUAL_USERNAME: &str = "home-network";
pub const MAX_RANGES: usize = 16;
pub const MAX_HOSTS: usize = 16;

/// The admin's LAN reader settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanSettings {
    pub enabled: bool,
    /// CIDR ranges (or single addresses) of the home network.
    pub ranges: Vec<String>,
    /// Extra host names the app is reached under on the home network
    /// (beyond the built-in home-network names, see [`host_allowed`]).
    pub hosts: Vec<String>,
}

/// Reader-level (and per-user) reads the virtual reader may *not* make.
/// Together with [`LAN_READS`] this classifies every reader-level `GET` of
/// the route table exactly once (a unit test checks it), so adding a
/// reader-level read fails the build's tests until someone decides which
/// list it belongs to. Requests to these routes, like to any route not in
/// [`LAN_READS`], are not marked by [`mark`] and so need a real sign-in.
pub const LAN_REFUSED_READS: &[&str] = &[
    // Receipts and warranty cards, and what is built from them.
    "/api/devices/{id}/attachments",
    "/api/attachments/{id}",
    "/api/devices/{id}/claim-pack",
    "/api/warranties",
    // Management: suggestions to approve, queues and drafts.
    "/api/devices/{id}/task-suggestions",
    "/api/inbox",
    "/api/nameplates",
    "/api/nameplates/{id}",
    "/api/nameplates/{id}/photo",
    "/api/source-watch",
    // Highlights and sticky notes: the household's working notes,
    // with author names; private ones are personal.
    "/api/documents/{id}/annotations",
    "/api/devices/{id}/annotations",
    // People and personal settings.
    "/api/assignees",
    "/api/notify/me",
    // Own passkeys and linked sign-ins.
    "/api/me/passkeys",
    "/api/me/identities",
    // A Paperless-linked document's file, fetched from Paperless-ngx on
    // demand: only for signed-in household members.
    "/api/documents/{id}/paperless/file",
    // "Ask your manuals": AI, for signed-in household members only.
    "/api/ask",
    // The Home Assistant integration's summary: a token or a
    // sign-in (warranty dates, reminders of the whole household).
    "/api/ha/summary",
    // The household's spaces: the guest reader sees the first space
    // only, and `/api/me` already names it.
    "/api/spaces",
    // Slim editions: made by signed-in users (the guest cannot
    // start one), fetched by the user who made it.
    "/api/slim/{id}",
    "/api/slim/{id}/file",
];

/// The routes the virtual reader may `GET` (and `HEAD`): an explicit
/// allow-list (default deny: a route that is in neither list is refused
/// too). What is served is still redacted for the home network: hidden
/// documents ([`HIDDEN_DOC_TYPES`]) are left out at the source (search,
/// lists, code index, labels, essentials, see [`hidden_for`]) and again by
/// [`mark`], which also blanks purchase prices, repair costs, currency,
/// sellers and warranty notes.
pub const LAN_READS: &[&str] = &[
    // Who is reading; per-user lists are empty for nobody in particular.
    "/api/me",
    "/api/favorites",
    "/api/recents",
    "/api/settings/languages",
    "/api/synonyms",
    // The library.
    "/api/locations",
    "/api/locations/{id}",
    "/api/brands",
    "/api/devices",
    "/api/devices/{id}",
    "/api/devices/{id}/photo",
    "/api/devices/{id}/log",
    "/api/devices/{id}/consumables",
    "/api/devices/{id}/tasks",
    "/api/devices/{id}/documents",
    "/api/devices/{id}/pins",
    "/api/devices/{id}/codes",
    "/api/devices/{id}/notes",
    // Confirmed recalls: safety information for everyone in the
    // home; suggestions are for editors only and never reach the guest.
    "/api/devices/{id}/recalls",
    // Cheat sheets: without any AI-derived line for guests.
    "/api/devices/{id}/cheat-sheet",
    "/api/devices/{id}/cheat-sheet.pdf",
    "/api/shopping-list",
    "/api/maintenance/due",
    "/api/presets",
    "/api/codes/{code}",
    "/api/labels",
    "/api/labels/{id}",
    "/api/house-essentials",
    "/api/house-essentials/{id}",
    // Documents and the viewer.
    "/api/documents",
    "/api/documents/{id}",
    "/api/documents/{id}/pins",
    "/api/documents/{id}/notes",
    "/api/documents/{id}/snapshot",
    "/api/documents/{id}/file",
    "/api/documents/{id}/pdf",
    "/api/documents/{id}/status",
    "/api/documents/{id}/toc",
    "/api/documents/{id}/chapters",
    "/api/documents/{id}/pages/{page}",
    "/api/documents/{id}/pages/{page}/thumb",
    "/api/documents/{id}/pages/{page}/matches",
    // Search.
    "/api/search",
    "/api/search/best",
];

/// Document types the virtual reader never sees:
/// receipts, and warranty papers (certificates usually show the price and
/// the seller).
pub const HIDDEN_DOC_TYPES: &[DocType] = &[DocType::Receipt, DocType::Warranty];

/// Ids of the documents hidden from the virtual reader
/// ([`HIDDEN_DOC_TYPES`]).
pub fn hidden_documents(conn: &Connection) -> Result<HashSet<i64>, ApiError> {
    let types: Vec<&str> = HIDDEN_DOC_TYPES.iter().map(|t| t.as_str()).collect();
    let placeholders = vec!["?"; types.len()].join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM documents WHERE doc_type IN ({placeholders})"
    ))?;
    let ids = stmt
        .query_map(manualhive_db::rusqlite::params_from_iter(types), |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<Result<HashSet<i64>, _>>()?;
    Ok(ids)
}

/// The documents the virtual reader's search leaves out: the hidden ones,
/// plus link documents whose owner-entered text (title, URL, notes,
/// timestamp labels, which make up their searchable page) mentions an
/// amount. Leaving such a link out of the search as a whole, whatever the
/// query, means neither its hits nor the totals can be used to probe what
/// the owner wrote; the link itself stays readable (with that text
/// scrubbed, see [`guest_page_text`]).
pub fn search_exclusions(conn: &Connection) -> Result<HashSet<i64>, ApiError> {
    let mut out = hidden_documents(conn)?;
    for link in manualhive_db::links::owner_texts(conn)? {
        if link.parts().any(mentions_amount) {
            out.insert(link.document_id);
        }
    }
    // Paperless-linked documents: their title and text are the
    // household's own archive; one that mentions an amount anywhere is
    // left out of guests' search as a whole, like such a link.
    for (id, title) in manualhive_db::integrations::paperless_documents(conn)? {
        if title.as_deref().is_some_and(mentions_amount) {
            out.insert(id);
        }
    }
    let mut stmt = conn.prepare(
        "SELECT p.document_id, p.text FROM pages p
           JOIN document_paperless dp ON dp.document_id = p.document_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, text) = row?;
        if !out.contains(&id) && mentions_amount(&text) {
            out.insert(id);
        }
    }
    Ok(out)
}

/// [`crate::handover::redact::has_amount`], also on the percent-decoded
/// text: a URL such as `/p/499%E2%82%AC` hides `499€` from the detector.
pub fn mentions_amount(text: &str) -> bool {
    crate::handover::redact::has_amount(text)
        || (text.contains('%') && crate::handover::redact::has_amount(&percent_decode(text)))
}

/// A Paperless document's page text for the home network: every line that
/// mentions an amount becomes `[redacted]`.
pub fn scrub_lines(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if mentions_amount(line) {
                crate::handover::redact::REDACTED
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The page text of a link document as the virtual reader may see it:
/// rebuilt with every owner-entered part scrubbed ([`scrub`]); the saved
/// web page's own text is kept. `None` for a document that is no link.
pub fn guest_page_text(conn: &Connection, id: i64) -> Result<Option<String>, ApiError> {
    Ok(manualhive_db::links::page_text_scrubbed(conn, id, &scrub)?)
}

/// The documents to leave out for `user` at the source (search, lists):
/// [`hidden_documents`] for the virtual reader, nothing for anyone else.
pub fn hidden_for(conn: &Connection, user: &CurrentUser) -> Result<HashSet<i64>, ApiError> {
    if user.via == AuthVia::Lan {
        hidden_documents(conn)
    } else {
        Ok(HashSet::new())
    }
}

/// Keys blanked (set to `null`) anywhere in a JSON response to the home
/// network: purchase prices, repair costs, sellers and warranty notes
/// (which often say where the receipt is or what was paid).
pub const REDACTED_KEYS: &[&str] = &[
    "price_cents",
    "cost_cents",
    "currency",
    "seller",
    "warranty_notes",
    // The Home Assistant device a device stands for.
    "ha_device_id",
];

/// `(object, key)` pairs blanked for the home network: the addresses of
/// the household's other servers — the Paperless-ngx origin of a
/// linked document and the Homebox page of a device.
pub const REDACTED_NESTED: &[(&str, &str)] = &[("paperless", "origin"), ("homebox", "url")];

/// Marks a request the virtual reader may make ([`mark`]). When the
/// authentication extractor admits the request ([`admit`]), it records the
/// ids of the hidden documents ([`HIDDEN_DOC_TYPES`]) here, which [`mark`]
/// then removes from the response. `document` is the `{id}` of a
/// `/documents/{id}/…` route: when it is hidden, [`admit`] answers 404
/// before the handler runs.
#[derive(Debug, Clone, Default)]
pub struct LanEligible {
    hidden: Arc<OnceLock<HashSet<i64>>>,
    document: Option<i64>,
}

impl LanEligible {
    /// The documents to hide, once the request was admitted.
    pub fn admitted(&self) -> Option<&HashSet<i64>> {
        self.hidden.get()
    }
}

/// Whether the virtual reader may make `method` on the route `path` (the
/// route as documented, e.g. `/api/devices/{id}`): a `GET` or `HEAD` of a
/// route in [`LAN_READS`].
pub fn route_allows(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD) && LAN_READS.contains(&path)
}

/// The largest JSON response [`mark`] redacts; larger ones are refused.
const MAX_REDACTED_BODY: usize = 64 * 1024 * 1024;

/// Route-layer middleware of the API: marks requests whose route the
/// virtual reader may use ([`route_allows`]; requests with an
/// `Authorization` header are never marked) and, when such a request was
/// served to the virtual reader, redacts the response: a hidden document
/// (any `/documents/{id}/…` route) is answered with 404, JSON is
/// [redacted](redact_json) and never cached.
pub async fn mark(mut req: Request, next: Next) -> Response {
    let mut eligible = None;
    if !req.headers().contains_key(header::AUTHORIZATION) {
        let path = req
            .extensions()
            .get::<MatchedPath>()
            .map(|p| p.as_str().to_owned());
        if let Some(path) = path {
            let full = if path.starts_with("/api/") {
                path
            } else {
                format!("/api{path}")
            };
            if route_allows(req.method(), &full) {
                let flag = LanEligible {
                    hidden: Arc::default(),
                    document: full
                        .starts_with("/api/documents/{id}")
                        .then(|| document_id(req.uri().path()))
                        .flatten(),
                };
                req.extensions_mut().insert(flag.clone());
                eligible = Some(flag);
            }
        }
    }
    let response = next.run(req).await;
    let Some(flag) = eligible else {
        return response;
    };
    let Some(hidden) = flag.admitted() else {
        return response;
    };
    // [`admit`] already refused a hidden document before the handler; this
    // is a second line, answered the same way.
    let response = if flag.document.is_some_and(|d| hidden.contains(&d)) {
        hidden_document()
    } else {
        response
    };
    redact_response(response, hidden, flag.document).await
}

/// The answer for a hidden document: the very 404 a missing document gets
/// (`DbError::NotFound("document")`); [`mark`] then adds the same headers
/// as to every response to the home network (`Cache-Control: no-store`).
fn hidden_document() -> Response {
    ApiError::from(manualhive_db::DbError::NotFound("document")).into_response()
}

/// The `{id}` of a `…/documents/{id}/…` request path.
fn document_id(path: &str) -> Option<i64> {
    let mut segments = path.split('/');
    segments.find(|s| *s == "documents")?;
    segments.next()?.parse().ok()
}

/// Percent-decodes `s` (`%XX` bytes, as in RFC 5987 `filename*`) on
/// bytes, so it never slices inside a multibyte character; a `%` not
/// followed by two hex digits is kept as it is; the result is decoded as
/// UTF-8 lossily (invalid sequences become U+FFFD).
fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A neutral `Content-Disposition` for the home network when the one sent
/// names a file whose name (the owner's title or file name) mentions an
/// amount: `document-<id>.<ext>` (`file` without a document id), the
/// extension from the content type. `None` when the header may stay.
pub fn neutral_disposition(headers: &HeaderMap, document: Option<i64>) -> Option<HeaderValue> {
    let value = headers.get(header::CONTENT_DISPOSITION)?;
    let raw = String::from_utf8_lossy(value.as_bytes()).into_owned();
    let decoded = percent_decode(&raw);
    if !crate::handover::redact::has_amount(&raw) && !crate::handover::redact::has_amount(&decoded)
    {
        return None;
    }
    let kind = raw
        .split(';')
        .next()
        .map(str::trim)
        .filter(|k| k.eq_ignore_ascii_case("attachment"))
        .unwrap_or("inline");
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ext = match mime.split(';').next().unwrap_or("").trim() {
        "application/pdf" => "pdf",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/tiff" => "tiff",
        "text/html" => "html",
        "application/zip" => "zip",
        _ => "bin",
    };
    let stem = document.map_or_else(|| "file".to_owned(), |d| format!("document-{d}"));
    HeaderValue::from_str(&format!("{kind}; filename=\"{stem}.{ext}\"")).ok()
}

async fn redact_response(
    mut response: Response,
    hidden: &HashSet<i64>,
    document: Option<i64>,
) -> Response {
    if let Some(v) = neutral_disposition(response.headers(), document) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, v);
    }
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if !is_json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REDACTED_BODY).await else {
        return ApiError::internal("response too large").into_response();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::ETAG);
    parts.headers.remove(header::LAST_MODIFIED);
    parts.headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if bytes.is_empty() {
        return Response::from_parts(parts, Body::empty());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return ApiError::internal("unexpected response").into_response();
    };
    redact_json(&mut value, hidden);
    let body = serde_json::to_vec(&value).unwrap_or_default();
    Response::from_parts(parts, Body::from(body))
}

/// Keys of owner-entered free text (and names derived from it) in API
/// responses: notes, essentials, task titles and notes, repair log
/// entries, code cards, pin and label titles, captions, device facts,
/// document titles and file names, link notes and timestamp labels,
/// shop and source links. A string under one of these keys (at any depth,
/// keys compared without case) that mentions an amount of money
/// ([`crate::handover::redact::has_amount`], the detector of the redacted
/// handover export) is replaced with `[redacted]` for the home network.
/// Manual page text (search snippets, page
/// text) is the manufacturer's, not the owner's, and is left alone.
pub const FREE_TEXT_KEYS: &[&str] = &[
    "body",
    "notes",
    "note",
    "caption",
    "title",
    "pin_title",
    "description",
    "remedy",
    "meaning",
    "code",
    "name",
    "device_name",
    "display_name",
    "brand",
    "model",
    "model_normalized",
    "serial",
    "category",
    "device_type",
    "icon_emoji",
    "original_filename",
    "filename",
    "label",
    "part_number",
    "url",
    "shop_url",
    "source_url",
    "who",
    "usage",
    "comment",
    "summary",
    "subject",
    "keywords",
    "author",
    "creator",
    "producer",
    "detail",
    "device_hint",
    "source",
    "found_by",
    "error",
    "terms",
    "term",
    "raw",
];

fn is_free_text(key: &str) -> bool {
    FREE_TEXT_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
        || key.to_ascii_lowercase().ends_with("_normalized")
}

/// Scrubs the value of a free-text key: a string (or every string in an
/// array of them, e.g. synonym `terms`) that mentions an amount becomes
/// `[redacted]`; anything else is redacted as usual. Whether something
/// was scrubbed.
fn scrub_free_text(v: &mut Value, hidden: &HashSet<i64>) -> bool {
    match v {
        Value::String(text) => {
            let hit = mentions_amount(text);
            if hit {
                *text = crate::handover::redact::REDACTED.to_owned();
            }
            hit
        }
        Value::Array(items) => {
            items.retain(|item| !is_hidden(item, hidden));
            let mut hit = false;
            for item in items {
                hit |= scrub_free_text(item, hidden);
            }
            hit
        }
        other => {
            redact_json(other, hidden);
            false
        }
    }
}

/// [`crate::handover::redact::scrub`] for the home network: the text, or
/// `[redacted]` when it mentions an amount.
pub fn scrub(text: &str) -> String {
    if mentions_amount(text) {
        crate::handover::redact::REDACTED.to_owned()
    } else {
        text.to_owned()
    }
}

/// Redacts a JSON response for the home network: strings under
/// [`FREE_TEXT_KEYS`] that mention an amount become `[redacted]`; every [`REDACTED_KEYS`]
/// key, at any depth, becomes `null`; custom fields that name or mention a
/// price go (as in a redacted handover, see
/// [`crate::handover::redact::price_field`]); array entries that are or
/// refer to a hidden document are dropped ([`is_hidden`]); a single object
/// that refers to one (an essential, a label) loses the reference.
pub fn redact_json(value: &mut Value, hidden: &HashSet<i64>) {
    match value {
        Value::Object(map) => {
            if map
                .get("document_id")
                .and_then(Value::as_i64)
                .is_some_and(|id| hidden.contains(&id))
            {
                for key in ["document_id", "page_no", "document", "pin_id", "pin_title"] {
                    if let Some(v) = map.get_mut(key) {
                        *v = Value::Null;
                    }
                }
            }
            for (parent, child) in REDACTED_NESTED {
                if let Some(Value::Object(inner)) = map.get_mut(*parent)
                    && let Some(v) = inner.get_mut(*child)
                {
                    *v = Value::Null;
                }
            }
            let mut scrubbed: Vec<String> = Vec::new();
            for (key, v) in map.iter_mut() {
                if REDACTED_KEYS.contains(&key.as_str()) {
                    *v = Value::Null;
                } else if is_free_text(key) {
                    if scrub_free_text(v, hidden) {
                        scrubbed.push(key.clone());
                    }
                } else if key == "custom_fields"
                    && let Value::Object(fields) = v
                {
                    fields.retain(|k, f| {
                        let text = match f {
                            Value::String(s) => s.clone(),
                            Value::Null => String::new(),
                            other => other.to_string(),
                        };
                        !crate::handover::redact::price_field(k, &text)
                    });
                } else {
                    redact_json(v, hidden);
                }
            }
            // A normalized copy goes with its source (`model` →
            // `model_normalized`, `code` → `code_key`, `name` → `slug`; a
            // lone `normalized` with any of them):
            // normalizing strips what the detector looks for.
            // A link whose address was scrubbed loses its saved copy too:
            // the copy names that address, so guests get it as missing
            // (`get_snapshot`) and its metadata goes with it.
            if scrubbed.iter().any(|k| k == "url")
                && let Some(v) = map.get_mut("snapshot")
            {
                *v = Value::Null;
            }
            if !scrubbed.is_empty() {
                let companions = scrubbed
                    .iter()
                    .flat_map(|k| {
                        let slug = (k == "name").then(|| "slug".to_owned());
                        [
                            Some(format!("{k}_normalized")),
                            Some(format!("{k}_key")),
                            Some(format!("{k}_norm")),
                            slug,
                        ]
                    })
                    .flatten()
                    .chain(["normalized".to_owned()]);
                for key in companions {
                    if let Some(v @ Value::String(_)) = map.get_mut(&key) {
                        *v = Value::String(crate::handover::redact::REDACTED.to_owned());
                    }
                }
            }
        }
        Value::Array(items) => {
            items.retain(|item| !is_hidden(item, hidden));
            for item in items {
                redact_json(item, hidden);
            }
        }
        _ => {}
    }
}

/// Whether a JSON object is hidden: a document of a [`HIDDEN_DOC_TYPES`]
/// type, a receipt or warranty-card attachment, or anything that refers to
/// a hidden document (`document_id`, or a nested `document` such as a
/// search hit).
pub fn is_hidden(item: &Value, hidden: &HashSet<i64>) -> bool {
    let Value::Object(map) = item else {
        return false;
    };
    let id_of = |v: Option<&Value>| v.and_then(Value::as_i64);
    map.get("doc_type")
        .and_then(Value::as_str)
        .is_some_and(|t| HIDDEN_DOC_TYPES.iter().any(|h| h.as_str() == t))
        || (map.contains_key("device_id")
            && matches!(
                map.get("kind").and_then(Value::as_str),
                Some("receipt" | "warranty_card")
            ))
        || id_of(map.get("document_id")).is_some_and(|id| hidden.contains(&id))
        || id_of(map.get("document").and_then(|d| d.get("id")))
            .is_some_and(|id| hidden.contains(&id))
}

/// The virtual reader's user record.
pub fn virtual_reader() -> User {
    User {
        id: 0,
        username: VIRTUAL_USERNAME.to_owned(),
        display_name: Some("Home network".to_owned()),
        role: Role::Reader,
        disabled: false,
        language_only: None,
        email: None,
        created_at: 0,
        updated_at: 0,
    }
}

/// The IPv4 ranges a LAN range must lie in.
const PRIVATE_V4: &[&str] = &[
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "169.254.0.0/16",
    "127.0.0.0/8",
];
/// The IPv6 ranges a LAN range may lie in at any width.
const PRIVATE_V6: &[&str] = &["fc00::/7", "fe80::/10", "::1/128"];
/// The narrowest a public IPv6 range must be.
const MIN_PUBLIC_V6_PREFIX: u8 = 48;

/// Checks one configured range: `Ok((network, warning))` or the reason it
/// is refused (see the module docs).
pub fn check_range(s: &str) -> Result<(IpNet, Option<String>), String> {
    let net = IpNet::parse(s).ok_or_else(|| {
        format!("{s:?} is not an address range (use e.g. 192.168.1.0/24 or fd00:1::/64)")
    })?;
    if net.prefix() == 0 {
        return Err(format!(
            "{s} matches every address; list your home network's range instead"
        ));
    }
    let inside = |list: &[&str]| {
        list.iter()
            .filter_map(|r| IpNet::parse(r))
            .any(|r| net.within(&r))
    };
    if net.addr().is_ipv4() {
        if inside(PRIVATE_V4) {
            return Ok((net, None));
        }
        return Err(format!(
            "{s} is not a home-network range: IPv4 ranges must lie in 10.0.0.0/8, \
             172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, 169.254.0.0/16 or 127.0.0.0/8"
        ));
    }
    if inside(PRIVATE_V6) {
        return Ok((net, None));
    }
    if net.prefix() >= MIN_PUBLIC_V6_PREFIX {
        return Ok((
            net,
            Some(format!(
                "{s} is a public IPv6 range: only list it if it is your own home network's prefix"
            )),
        ));
    }
    Err(format!(
        "{s} is too broad: public IPv6 ranges must be /{MIN_PUBLIC_V6_PREFIX} or narrower"
    ))
}

/// Checks a host name the admin lists: a DNS name or an IP literal,
/// returned lowercased.
pub fn check_host(s: &str) -> Result<String, String> {
    let h = s.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = !h.is_empty()
        && h.len() <= 253
        && (h.parse::<IpAddr>().is_ok()
            || h.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }));
    if ok {
        Ok(h)
    } else {
        Err(format!("{s:?} is not a host name"))
    }
}

/// Suffixes of names that only resolve inside a home network.
const HOME_SUFFIXES: &[&str] = &[
    ".local",
    ".lan",
    ".home",
    ".home.arpa",
    ".internal",
    ".localdomain",
    ".localhost",
];

/// The host part of a `Host` header value (`host`, `host:port`,
/// `[v6]:port`), lowercased, without a trailing dot.
pub fn host_name(value: &str) -> Option<String> {
    let v = value.trim();
    let host = if let Some(rest) = v.strip_prefix('[') {
        rest.split_once(']')?.0
    } else if v.matches(':').count() > 1 {
        // A bare IPv6 address.
        v
    } else {
        v.split(':').next()?
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether `host` (from [`host_name`]) is a name the app is reached under
/// on the home network (see the module docs).
pub fn host_allowed(host: &str, public_host: Option<&str>, extra: &[String]) -> bool {
    host.parse::<IpAddr>().is_ok()
        || host == "localhost"
        || !host.contains('.')
        || HOME_SUFFIXES.iter().any(|s| host.ends_with(s))
        || public_host.is_some_and(|p| p.eq_ignore_ascii_case(host))
        || extra.iter().any(|h| h == host)
}

/// The stored settings (defaults when unset).
pub fn load(conn: &Connection) -> Result<LanSettings, ApiError> {
    Ok(settings::get::<LanSettings>(conn, SETTINGS_KEY)?.unwrap_or_default())
}

fn public_host(conn: &Connection) -> Result<Option<String>, ApiError> {
    let base: Option<String> = settings::get(conn, crate::api::labels::PUBLIC_BASE_URL)?;
    Ok(base.and_then(|b| url::Url::parse(&b).ok()).and_then(|u| {
        u.host_str()
            .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
    }))
}

/// The origin a request was sent to, as `(scheme, host, port)`: behind a
/// trusted proxy the scheme it reports (`X-Forwarded-Proto`/`Forwarded`),
/// its `X-Forwarded-Host` (else `Host`) and, when that has no port, its
/// `X-Forwarded-Port`; otherwise `http` (the server itself speaks plain
/// HTTP) and `Host`. A port still missing is the scheme's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOrigin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

/// The port of a `Host`-style value (`host:port`, `[v6]:port`), if any.
fn host_port(value: &str) -> Option<u16> {
    let v = value.trim();
    let tail = if let Some(rest) = v.strip_prefix('[') {
        rest.split_once(']')?.1.strip_prefix(':')?
    } else if v.matches(':').count() == 1 {
        v.split_once(':')?.1
    } else {
        return None;
    };
    tail.parse().ok()
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "https" { 443 } else { 80 }
}

fn request_origin(headers: &HeaderMap, peer_trusted: bool) -> Option<RequestOrigin> {
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let scheme = if peer_trusted {
        crate::auth::forwarded_proto(headers)
            .filter(|p| p == "http" || p == "https")
            .unwrap_or_else(|| "http".to_owned())
    } else {
        "http".to_owned()
    };
    let forwarded_host = if peer_trusted {
        first("x-forwarded-host")
    } else {
        None
    };
    let raw = forwarded_host.or_else(|| first(header::HOST.as_str()))?;
    let host = host_name(&raw)?;
    let port = host_port(&raw)
        .or_else(|| {
            peer_trusted
                .then(|| first("x-forwarded-port").and_then(|p| p.parse().ok()))
                .flatten()
        })
        .unwrap_or_else(|| default_port(&scheme));
    Some(RequestOrigin { scheme, host, port })
}

/// Headers that say a request was forwarded by a proxy.
const FORWARDING_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "x-forwarded-host",
];

/// The client address the LAN check judges, strictly: the TCP peer when it
/// is not a trusted proxy and sent no forwarding headers at all (an
/// untrusted peer that claims to forward for someone is refused), else the
/// nearest untrusted `X-Forwarded-For` hop ([`crate::auth::forwarded_client`]).
/// `None` (refuse) when a trusted proxy sent no `X-Forwarded-For` (only
/// `Forwarded` or `X-Real-IP`, which are not evaluated, or nothing: the
/// client is unknown), when a hop is unparsable, or when every hop is a
/// trusted proxy.
pub fn lan_client(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> Option<IpAddr> {
    let peer = peer.to_canonical();
    if !crate::auth::is_trusted_proxy(peer, trusted) {
        let forwarded = FORWARDING_HEADERS.iter().any(|h| headers.contains_key(*h));
        return (!forwarded).then_some(peer);
    }
    if !headers.contains_key("x-forwarded-for") {
        return None;
    }
    crate::auth::forwarded_client(headers, trusted)
}

/// Whether the request comes from a page of the app itself: refused when
/// the browser says it is cross-site or same-site (`Sec-Fetch-Site`), or
/// when it carries an `Origin` whose scheme, host or port differs from the
/// origin it was sent to (`null` included). Without cookies a cross-origin
/// page cannot read the response anyway (no CORS), but it could still
/// embed images or probe; this keeps the virtual reader to the app's own
/// pages and to direct visits.
fn same_origin(headers: &HeaderMap, target: &RequestOrigin) -> bool {
    if let Some(site) = headers.get("sec-fetch-site")
        && !matches!(site.to_str(), Ok("same-origin" | "none"))
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    origin.to_str().is_ok_and(|o| origin_is(o, target))
}

/// Whether the request described by `parts` (which has no valid
/// credentials) is admitted as the virtual reader (see the module docs).
/// On admission the documents to hide are recorded in its
/// [`LanEligible`] marker.
pub async fn admit(parts: &Parts, state: &AppState) -> Result<bool, ApiError> {
    let Some(flag) = parts.extensions.get::<LanEligible>() else {
        return Ok(false);
    };
    if !matches!(parts.method, Method::GET | Method::HEAD) {
        return Ok(false);
    }
    if !home_network(parts, state, true).await? {
        return Ok(false);
    }
    let hidden = db(state, |conn| hidden_documents(conn)).await?;
    let refused = flag.document.is_some_and(|d| hidden.contains(&d));
    let _ = flag.hidden.set(hidden);
    if refused {
        // Like a missing document, before the handler runs.
        return Err(manualhive_db::DbError::NotFound("document").into());
    }
    Ok(true)
}

/// Whether the request comes from the home network, judged as for the
/// virtual reader (whatever its method): a known client address in one of
/// the configured ranges ([`lan_client`]), a home-network `Host`
/// ([`host_allowed`]) and not cross-site ([`same_origin`]). With
/// `require_enabled` the LAN reader switch must be on as well; the MCP
/// endpoint's no-auth mode has a switch of its own and only reuses
/// the ranges and host names.
pub async fn home_network(
    parts: &Parts,
    state: &AppState,
    require_enabled: bool,
) -> Result<bool, ApiError> {
    let Some(peer) = crate::auth::peer_addr(parts) else {
        return Ok(false);
    };
    let trusted = &state.config.trusted_proxies;
    let Some(client) = lan_client(peer, &parts.headers, trusted) else {
        return Ok(false);
    };
    let peer_trusted = crate::auth::is_trusted_proxy(peer, trusted);
    let Some(target) = request_origin(&parts.headers, peer_trusted) else {
        return Ok(false);
    };
    if !same_origin(&parts.headers, &target) {
        return Ok(false);
    }
    let host = target.host;
    let (lan, public) = db(state, |conn| Ok((load(conn)?, public_host(conn)?))).await?;
    if (require_enabled && !lan.enabled) || !host_allowed(&host, public.as_deref(), &lan.hosts) {
        return Ok(false);
    }
    Ok(lan
        .ranges
        .iter()
        .filter_map(|r| check_range(r).ok())
        .any(|(net, _)| net.contains(client)))
}

/// The origin `parts` was sent to ([`RequestOrigin`]; forwarded values
/// only from a trusted proxy), `None` without a usable `Host`.
pub fn request_target(parts: &Parts, state: &AppState) -> Option<RequestOrigin> {
    let peer_trusted = crate::auth::peer_addr(parts)
        .is_some_and(|p| crate::auth::is_trusted_proxy(p, &state.config.trusted_proxies));
    request_origin(&parts.headers, peer_trusted)
}

/// Whether `origin` (an `Origin` header value) names `target` exactly
/// (scheme, host and port; `null` and garbage never do).
pub fn origin_is(origin: &str, target: &RequestOrigin) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let host = url
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase());
    url.scheme() == target.scheme
        && host.as_deref() == Some(target.host.as_str())
        && url.port_or_known_default() == Some(target.port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::spec::Access;

    /// The documents hidden from the virtual reader are the ones no AI
    /// feature reads (besides links): one list of types.
    #[test]
    fn hidden_types_are_the_types_ai_never_reads() {
        let hidden: Vec<&str> = HIDDEN_DOC_TYPES.iter().map(|t| t.as_str()).collect();
        assert_eq!(hidden, manualhive_db::ai_text::NEVER_READ_DOC_TYPES);
    }

    #[test]
    fn ranges_must_be_home_networks() {
        for ok in [
            "192.168.0.0/16",
            "192.168.1.0/24",
            "10.0.0.0/8",
            "172.16.5.0/24",
            "100.64.0.0/10",
            "127.0.0.1",
            "fd00::/8",
            "fd12:3456:789a::/48",
            "fe80::/10",
            "::ffff:192.168.0.0/112",
        ] {
            let (_, warning) = check_range(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
            assert_eq!(warning, None, "{ok}");
        }
        for bad in [
            "0.0.0.0/0",
            "::/0",
            "::ffff:0.0.0.0/96",
            "192.0.0.0/2",
            "8.8.8.0/24",
            "10.0.0.0/7",
            "2001:db8::/32",
            "garbage",
            "192.168.1.0/33",
        ] {
            assert!(check_range(bad).is_err(), "{bad}");
        }
        let (_, warning) = check_range("2001:db8:1::/48").unwrap();
        assert!(warning.unwrap().contains("public"));
    }

    #[test]
    fn hosts() {
        assert_eq!(
            host_name("192.168.1.5:8080").as_deref(),
            Some("192.168.1.5")
        );
        assert_eq!(host_name("[fd00::1]:8080").as_deref(), Some("fd00::1"));
        assert_eq!(host_name("Manuals.LAN.").as_deref(), Some("manuals.lan"));
        for ok in [
            "192.168.1.5",
            "fd00::1",
            "localhost",
            "nas",
            "manuals.local",
            "hive.home.arpa",
            "hive.fritz.box",
        ] {
            let extra = ["hive.fritz.box".to_owned()];
            assert!(
                host_allowed(ok, Some("manuals.example.com"), &extra),
                "{ok}"
            );
        }
        assert!(host_allowed(
            "manuals.example.com",
            Some("manuals.example.com"),
            &[]
        ));
        for bad in ["evil.example", "rebind.attacker.com", "local.evil.com"] {
            assert!(
                !host_allowed(bad, Some("manuals.example.com"), &[]),
                "{bad}"
            );
        }
        assert_eq!(check_host("Hive.Fritz.Box.").unwrap(), "hive.fritz.box");
        assert!(check_host("a b").is_err() && check_host("").is_err());
    }

    #[test]
    fn only_listed_reads_qualify() {
        assert!(route_allows(&Method::GET, "/api/search"));
        assert!(route_allows(&Method::HEAD, "/api/documents/{id}/file"));
        assert!(route_allows(&Method::GET, "/api/me"));
        assert!(!route_allows(&Method::POST, "/api/favorites"));
        assert!(!route_allows(&Method::GET, "/api/users"));
        assert!(!route_allows(&Method::GET, "/api/assignees"));
        assert!(!route_allows(&Method::GET, "/api/devices/{id}/attachments"));
        assert!(!route_allows(&Method::GET, "/api/attachments/{id}"));
        assert!(!route_allows(&Method::GET, "/api/devices/{id}/claim-pack"));
        assert!(!route_allows(&Method::GET, "/api/settings/lan-reader"));
        // Admin reads are refused by default (not a reader-level route, so
        // not listed in LAN_REFUSED_READS).
        assert!(!route_allows(
            &Method::GET,
            "/api/settings/sign-in/recovery"
        ));
        assert!(!route_allows(&Method::GET, "/api/settings/home-assistant"));
        assert!(!route_allows(&Method::GET, "/api/home-assistant/coverage"));
        assert!(!route_allows(&Method::GET, "/api/nope"));
    }

    #[test]
    fn every_reader_read_is_classified_exactly_once() {
        use std::collections::BTreeSet;
        let table: Vec<_> = crate::route_table();
        let reads: BTreeSet<&str> = table
            .iter()
            .filter(|d| {
                d.ops.iter().any(|op| {
                    op.method == Method::GET && matches!(op.access, Access::Reader | Access::Signed)
                })
            })
            .map(|d| d.path.as_str())
            .collect();
        let allowed: BTreeSet<&str> = LAN_READS.iter().copied().collect();
        let refused: BTreeSet<&str> = LAN_REFUSED_READS.iter().copied().collect();
        assert_eq!(allowed.len(), LAN_READS.len(), "duplicates in LAN_READS");
        assert_eq!(
            refused.len(),
            LAN_REFUSED_READS.len(),
            "duplicates in LAN_REFUSED_READS"
        );
        let both: Vec<_> = allowed.intersection(&refused).collect();
        assert!(both.is_empty(), "in both lists: {both:?}");
        let unclassified: Vec<_> = reads
            .iter()
            .filter(|p| !allowed.contains(*p) && !refused.contains(*p))
            .collect();
        assert!(
            unclassified.is_empty(),
            "reader-level GETs not classified in LAN_READS or LAN_REFUSED_READS: {unclassified:#?}"
        );
        let stale: Vec<_> = allowed
            .union(&refused)
            .filter(|p| !reads.contains(*p))
            .collect();
        assert!(
            stale.is_empty(),
            "listed but not a reader-level GET route: {stale:?}"
        );
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn lan_client_fails_closed() {
        let trusted = [IpNet::parse("127.0.0.1").unwrap()];
        let peer = ip("127.0.0.1");
        let client = |pairs: &[(&'static str, &str)]| lan_client(peer, &headers(pairs), &trusted);
        // Through the proxy: the forwarded address, ports, brackets and zones stripped.
        assert_eq!(
            client(&[("x-forwarded-for", "192.168.1.7")]),
            Some(ip("192.168.1.7"))
        );
        assert_eq!(
            client(&[("x-forwarded-for", "8.8.8.8:1234")]),
            Some(ip("8.8.8.8"))
        );
        assert_eq!(
            client(&[("x-forwarded-for", "[2001:db8::1]:443")]),
            Some(ip("2001:db8::1"))
        );
        assert_eq!(
            client(&[("x-forwarded-for", "fe80::1%eth0")]),
            Some(ip("fe80::1"))
        );
        // The proxy itself is never the client.
        assert_eq!(client(&[]), None);
        assert_eq!(client(&[("forwarded", "for=8.8.8.8")]), None);
        assert_eq!(client(&[("x-real-ip", "8.8.8.8")]), None);
        assert_eq!(client(&[("x-forwarded-for", "127.0.0.1")]), None);
        assert_eq!(client(&[("x-forwarded-for", "garbage")]), None);
        assert_eq!(
            client(&[("x-forwarded-for", "192.168.1.7, nonsense")]),
            None
        );
        // An untrusted peer must not claim to forward.
        let home = ip("192.168.1.5");
        assert_eq!(lan_client(home, &HeaderMap::new(), &trusted), Some(home));
        for h in FORWARDING_HEADERS {
            assert_eq!(
                lan_client(home, &headers(&[(h, "192.168.1.6")]), &trusted),
                None,
                "{h}"
            );
        }
    }

    #[test]
    fn only_same_origin_requests() {
        let target = request_origin(&headers(&[("host", "192.168.1.10:8080")]), false).unwrap();
        assert_eq!(
            target,
            RequestOrigin {
                scheme: "http".into(),
                host: "192.168.1.10".into(),
                port: 8080
            }
        );
        let ok = |pairs: &[(&'static str, &str)]| same_origin(&headers(pairs), &target);
        assert!(ok(&[]));
        assert!(ok(&[("sec-fetch-site", "same-origin")]));
        assert!(ok(&[("sec-fetch-site", "none")]));
        assert!(!ok(&[("sec-fetch-site", "cross-site")]));
        assert!(!ok(&[("sec-fetch-site", "same-site")]));
        assert!(ok(&[("origin", "http://192.168.1.10:8080")]));
        // Scheme, host and port must all match.
        assert!(!ok(&[("origin", "http://192.168.1.10:9090")]));
        assert!(!ok(&[("origin", "http://192.168.1.10")]));
        assert!(!ok(&[("origin", "https://192.168.1.10:8080")]));
        assert!(!ok(&[("origin", "https://evil.example")]));
        assert!(!ok(&[("origin", "null")]));
        // Default ports, and behind a trusted proxy its reported origin.
        let plain = request_origin(&headers(&[("host", "hive.lan")]), false).unwrap();
        assert!(same_origin(
            &headers(&[("origin", "http://hive.lan")]),
            &plain
        ));
        assert!(same_origin(
            &headers(&[("origin", "http://hive.lan:80")]),
            &plain
        ));
        let proxied = request_origin(
            &headers(&[
                ("host", "127.0.0.1:8080"),
                ("x-forwarded-host", "hive.lan"),
                ("x-forwarded-proto", "https"),
            ]),
            true,
        )
        .unwrap();
        assert_eq!((proxied.scheme.as_str(), proxied.port), ("https", 443));
        assert!(same_origin(
            &headers(&[("origin", "https://hive.lan")]),
            &proxied
        ));
        assert!(!same_origin(
            &headers(&[("origin", "http://hive.lan")]),
            &proxied
        ));
        // X-Forwarded-Port counts behind a trusted proxy even without
        // X-Forwarded-Host, but not over a port in Host.
        let port_only = request_origin(
            &headers(&[
                ("host", "hive.lan"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-port", "8443"),
            ]),
            true,
        )
        .unwrap();
        assert_eq!(port_only.port, 8443);
        assert!(same_origin(
            &headers(&[("origin", "https://hive.lan:8443")]),
            &port_only
        ));
        assert!(!same_origin(
            &headers(&[("origin", "https://hive.lan")]),
            &port_only
        ));
        let with_port = request_origin(
            &headers(&[("host", "hive.lan:9000"), ("x-forwarded-port", "8443")]),
            true,
        )
        .unwrap();
        assert_eq!(with_port.port, 9000);
        let untrusted = request_origin(
            &headers(&[("host", "hive.lan"), ("x-forwarded-port", "8443")]),
            false,
        )
        .unwrap();
        assert_eq!(untrusted.port, 80);
        // An untrusted peer's forwarding headers are ignored.
        let direct = request_origin(
            &headers(&[("host", "hive.lan:8080"), ("x-forwarded-proto", "https")]),
            false,
        )
        .unwrap();
        assert_eq!((direct.scheme.as_str(), direct.port), ("http", 8080));
        assert_eq!(host_port("[fd00::1]:8443"), Some(8443));
        assert_eq!(host_port("fd00::1"), None);
    }

    #[test]
    fn amounts_hidden_by_percent_encoding_are_found() {
        assert!(!crate::handover::redact::has_amount(
            "https://shop.example/p/499%E2%82%AC"
        ));
        assert!(mentions_amount("https://shop.example/p/499%E2%82%AC"));
        assert!(mentions_amount("https://shop.example/p/499€"));
        assert!(!mentions_amount("https://shop.example/p/manual%20v2"));
        assert!(!mentions_amount("100%"));
        assert_eq!(scrub("/p/499%E2%82%AC"), "[redacted]");
        let mut v = serde_json::json!({ "url": "https://shop.example/p/499%E2%82%AC",
                                        "snapshot": { "size": 1 } });
        redact_json(&mut v, &HashSet::new());
        assert_eq!(v["url"], "[redacted]");
        assert_eq!(v["snapshot"], Value::Null);
        // Derived copies go with their source.
        let mut v = serde_json::json!([{ "code": "EUR 799", "code_key": "EUR799", "meaning": "x" },
                                       { "name": "Paid 499 EUR", "slug": "paid-499-eur" },
                                       { "code": "E24", "code_key": "E24" }]);
        redact_json(&mut v, &HashSet::new());
        assert_eq!(v[0]["code_key"], "[redacted]");
        assert_eq!(v[1]["slug"], "[redacted]");
        assert_eq!(v[2]["code_key"], "E24");
    }

    #[test]
    fn percent_decoding_is_byte_safe() {
        assert_eq!(
            percent_decode("Kaufpreis%20499%20%E2%82%AC.pdf"),
            "Kaufpreis 499 €.pdf"
        );
        assert_eq!(percent_decode("%e2%82%ac"), "€");
        // Non-ASCII right after `%`, truncated and invalid escapes: kept.
        assert_eq!(percent_decode("%€1"), "%€1");
        assert_eq!(percent_decode("a%€"), "a%€");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%4"), "%4");
        assert_eq!(percent_decode("%zz%2"), "%zz%2");
        assert_eq!(percent_decode("ü%"), "ü%");
        // Invalid UTF-8 after decoding: replacement characters, no panic.
        assert_eq!(percent_decode("%FF%FE"), "\u{FFFD}\u{FFFD}");
        assert_eq!(percent_decode("%E2%82"), "\u{FFFD}");
    }

    #[test]
    fn redaction() {
        let hidden: HashSet<i64> = [7].into();
        let mut v = serde_json::json!({
            "name": "Fridge",
            "custom_fields": {"Colour": "white", "Kaufpreis": "649 EUR", "Note": "paid 120 EUR"},
            "price_cents": 49900,
            "currency": "EUR",
            "seller": "Shop",
            "warranty_notes": "receipt in the drawer",
            "documents": [
                {"id": 1, "doc_type": "manual"},
                {"id": 7, "doc_type": "receipt"},
                {"id": 8, "doc_type": "warranty"}
            ],
            "log": [{"cost_cents": 100, "note": "repair"}],
            "hits": [{"document": {"id": 7}}, {"document": {"id": 1}}],
            "pins": [{"document_id": 7}, {"document_id": 1}],
            "attachments": [{"device_id": 1, "kind": "receipt"}, {"device_id": 1, "kind": "nameplate"}],
            "homebox": {"item_id": "abc", "url": "http://homebox.lan/item/abc"},
            "ha_device_id": "0f1e",
            "linked": {"paperless": {"paperless_id": 3, "origin": "http://paperless.lan:8000"}}
        });
        redact_json(&mut v, &hidden);
        assert_eq!(
            v,
            serde_json::json!({
                "name": "Fridge",
                "custom_fields": {"Colour": "white"},
                "price_cents": null,
                "currency": null,
                "seller": null,
                "warranty_notes": null,
                "documents": [{"id": 1, "doc_type": "manual"}],
                "log": [{"cost_cents": null, "note": "repair"}],
                "hits": [{"document": {"id": 1}}],
                "pins": [{"document_id": 1}],
                "attachments": [{"device_id": 1, "kind": "nameplate"}],
                "homebox": {"item_id": "abc", "url": null},
                "ha_device_id": null,
                "linked": {"paperless": {"paperless_id": 3, "origin": null}}
            })
        );
        let mut texts = serde_json::json!({
            "body": "Kaufpreis 499 € – Beleg im Ordner",
            "title": "Descale",
            "notes": "Reparaturkosten 80 EUR letztes Mal",
            "pdf_metadata": {"Title": "Invoice 1.299,00 Euro"},
            "query": "499 €",
            "snippet": {"text": "Spare part costs 12 €", "highlights": []},
            "timestamps": [{"label": "paid 120 EUR", "seconds": 5}]
        });
        redact_json(&mut texts, &hidden);
        assert_eq!(
            texts,
            serde_json::json!({
                "body": "[redacted]",
                "title": "Descale",
                "notes": "[redacted]",
                "pdf_metadata": {"Title": "[redacted]"},
                "query": "499 €",
                "snippet": {"text": "Spare part costs 12 €", "highlights": []},
                "timestamps": [{"label": "[redacted]", "seconds": 5}]
            })
        );
        let mut companions = serde_json::json!({
            "model": "Kaufpreis 499 €", "model_normalized": "kaufpreis499",
            "raw": "E24", "normalized": "E24",
            "terms": ["Kaufpreis 499 €", "Anschaffung"],
            "import": {"source": "email", "detail": "paid 120 EUR", "device_hint": "Preis 80 €"},
            "pdf_metadata": {"Author": "Invoice 12 €", "Creator": "Writer", "Producer": "99 € Inc"}
        });
        redact_json(&mut companions, &hidden);
        assert_eq!(
            companions,
            serde_json::json!({
                // A lone `normalized` goes with anything scrubbed beside it.
                "model": "[redacted]", "model_normalized": "[redacted]",
                "raw": "E24", "normalized": "[redacted]",
                "terms": ["[redacted]", "Anschaffung"],
                "import": {"source": "email", "detail": "[redacted]", "device_hint": "[redacted]"},
                "pdf_metadata": {"Author": "[redacted]", "Creator": "Writer", "Producer": "[redacted]"}
            })
        );
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/pdf"),
        );
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static(
                "inline; filename=\"Kaufpreis 499 _.pdf\"; filename*=UTF-8''Kaufpreis%20499%20%E2%82%AC.pdf",
            ),
        );
        assert_eq!(
            neutral_disposition(&h, Some(4)).unwrap(),
            "inline; filename=\"document-4.pdf\""
        );
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename*=UTF-8''Rechnung%20%E2%82%AC.png"),
        );
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
        assert_eq!(
            neutral_disposition(&h, None).unwrap(),
            "attachment; filename=\"file.png\""
        );
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline; filename=\"Dishwasher manual.pdf\""),
        );
        assert_eq!(neutral_disposition(&h, Some(4)), None);
        let mut label = serde_json::json!({
            "id": "7K2Q", "device_id": 1, "pin_id": 3, "pin_title": "Proof of purchase",
            "document_id": 7, "page_no": 1
        });
        redact_json(&mut label, &hidden);
        assert_eq!(
            label,
            serde_json::json!({
                "id": "7K2Q", "device_id": 1, "pin_id": null, "pin_title": null,
                "document_id": null, "page_no": null
            })
        );
        let mut essential =
            serde_json::json!({"title": "Paperwork", "document_id": 7, "page_no": 1});
        redact_json(&mut essential, &hidden);
        assert_eq!(
            essential,
            serde_json::json!({"title": "Paperwork", "document_id": null, "page_no": null})
        );
        assert_eq!(document_id("/api/documents/12/file"), Some(12));
        assert_eq!(document_id("/documents/12"), Some(12));
        assert_eq!(document_id("/api/devices/3"), None);
    }
}
