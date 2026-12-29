//! Error-code cards and the cross-device code index. Readers may
//! read; editors (and admins) may change.
//!
//! * `GET  /api/devices/{id}/codes` — the device's cards (its own and the
//!   suggestions found in its documents), hidden ones included: confirmed
//!   first, then by code.
//! * `POST /api/devices/{id}/codes` `{code, meaning?, remedy?, document_id?,
//!   page_no?}` — a confirmed card of the device's own, 201.
//! * `PATCH /api/code-cards/{id}` `{code?, meaning?, remedy?, status?,
//!   document_id?, page_no?}` — edit, confirm (`status: confirmed`), hide
//!   (`hidden`) or restore (`suggested`). A suggestion found in a document
//!   is shared by every device the document is linked to.
//! * `DELETE /api/code-cards/{id}` — own cards only (suggestions are hidden).
//! * `GET  /api/codes/{code}` — where a code is explained: devices with a
//!   card or a page carrying the code, best guess first. Within a device,
//!   confirmed cards, then suggested cards, then pages that mention the code
//!   (pages already behind a card are not repeated). Matching is exact on the
//!   code key: `E2` never finds `E24` or `E20`; `E02`, `E-2`
//!   and `e2` find `E2`; `F28` finds `F.28` and `F5E1` finds `F5 E1` (and
//!   the reverse). Short display codes (`dE`, `UE`, `4C`, `L`) are looked
//!   up in any letter case (`de` finds `dE`): only pages and cards that
//!   carry them as a code match (`manualhive_core::lookup_code_key`). A
//!   query that is neither gives no results.
//!
//! Ranking of devices: a card for the code +10, a confirmed one +2 more, a
//! page mentioning the code +1, the user's favorite +3, recently opened by the
//! user (the device, or one of its documents) +2 fading to +1 with age of the
//! visit among the user's recents; ties by name.

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::code_cards::{self, Card, CardInput, CardStatus, CardUpdate, CodePage};
use manualhive_db::documents::{self, Document};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{DbError, brands, devices, favorites};
use serde::Serialize;

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

/// Longest `{code}` accepted by the code index.
pub const MAX_CODE_QUERY: usize = 64;
/// Most devices in a code index answer.
pub const MAX_DEVICES: usize = 50;

pub async fn device_cards(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Card>>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            let guest = current.via == crate::auth::AuthVia::Lan;
            let hidden = if guest {
                crate::lan::search_exclusions(conn)?
            } else {
                HashSet::new()
            };
            let mut cards = code_cards::for_device(conn, id)?;
            // Guests: no card from a document search leaves out, and none
            // whose own code is an amount (as in `lookup`).
            cards.retain(|c| {
                !c.document_id.is_some_and(|d| hidden.contains(&d))
                    && !(guest && crate::lan::mentions_amount(&c.code))
            });
            Ok(cards)
        })
        .await?,
    ))
}

pub async fn create_card(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<CardInput>,
) -> Result<(StatusCode, Json<Card>), ApiError> {
    let card = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(code_cards::create(tx, id, &input)?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(card)))
}

pub async fn update_card(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(u): ApiJson<CardUpdate>,
) -> Result<Json<Card>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(code_cards::update(tx, id, &u)?))
        })
        .await?,
    ))
}

pub async fn delete_card(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(code_cards::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize)]
pub struct CodeDevice {
    pub id: i64,
    pub name: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub icon_emoji: Option<String>,
    pub photo_sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DocRef {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Serialize)]
pub struct CodePageHit {
    pub document: DocRef,
    pub page: i64,
    /// The code as printed on the page.
    pub raw: String,
    pub lang: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CodeCardHit {
    #[serde(flatten)]
    pub card: Card,
    /// The card's document, when it has one.
    pub document: Option<DocRef>,
}

#[derive(Debug, Serialize)]
pub struct CodeDeviceGroup {
    pub device: CodeDevice,
    pub favorite: bool,
    /// Confirmed cards first, then suggested ones.
    pub cards: Vec<CodeCardHit>,
    /// Pages mentioning the code that no card of this device points at.
    pub pages: Vec<CodePageHit>,
    pub score: f32,
}

#[derive(Debug, Serialize)]
pub struct CodeIndex {
    pub query: String,
    /// The code key looked up; `null` when the query is not code-shaped.
    pub key: Option<String>,
    /// Best guess first.
    pub devices: Vec<CodeDeviceGroup>,
    /// Pages of documents not linked to any device (Inbox).
    pub other_pages: Vec<CodePageHit>,
}

fn doc_title(d: &Document) -> String {
    manualhive_core::display_title(
        d.title.as_deref(),
        d.pdf_metadata
            .as_ref()
            .and_then(|m| m.get("Title"))
            .and_then(|t| t.as_str()),
        &d.original_filename,
    )
}

/// Ranking boosts of the user's favorite and recently opened devices.
fn personal_boosts(
    conn: &Connection,
    user_id: i64,
) -> Result<(HashSet<i64>, HashMap<i64, f32>), ApiError> {
    let favs: HashSet<i64> = favorites::list_favorites(conn, user_id)?
        .into_iter()
        .filter_map(|f| f.device_id)
        .collect();
    let recents = favorites::list_recents(conn, user_id, favorites::MAX_RECENTS)?;
    let n = recents.len().max(1) as f32;
    let mut boost: HashMap<i64, f32> = HashMap::new();
    let mut doc_devices: HashMap<i64, Vec<i64>> = HashMap::new();
    for (i, r) in recents.iter().enumerate() {
        // Newest first: 2.0 for the newest visit, fading towards 1.0.
        let b = 2.0 - i as f32 / n;
        let mut ids = Vec::new();
        if let Some(d) = r.device_id {
            ids.push(d);
        }
        if let Some(doc) = r.document_id {
            let devs = match doc_devices.get(&doc) {
                Some(v) => v.clone(),
                None => {
                    let v: Vec<i64> = documents::devices_of(conn, doc)?
                        .into_iter()
                        .map(|d| d.id)
                        .collect();
                    doc_devices.insert(doc, v.clone());
                    v
                }
            };
            ids.extend(devs);
        }
        for id in ids {
            let e = boost.entry(id).or_insert(0.0);
            *e = e.max(b);
        }
    }
    Ok((favs, boost))
}

/// `hidden`: documents left out for the reader (for guests
/// [`crate::lan::search_exclusions`]); cards that point into them and their pages
/// are not listed (nor is a device that only had those).
pub(crate) fn lookup(
    conn: &Connection,
    user_id: i64,
    query: String,
    hidden: &HashSet<i64>,
    guest: bool,
    spaces: &[i64],
) -> Result<CodeIndex, ApiError> {
    let Some(key) = manualhive_core::lookup_code_key(&query) else {
        return Ok(CodeIndex {
            query,
            key: None,
            devices: Vec::new(),
            other_pages: Vec::new(),
        });
    };
    let mut docs: HashMap<i64, Option<DocRef>> = HashMap::new();
    let mut doc_ref = |conn: &Connection, id: i64| -> Result<Option<DocRef>, ApiError> {
        if let Some(d) = docs.get(&id) {
            return Ok(d.as_ref().map(|d| DocRef {
                id: d.id,
                title: d.title.clone(),
            }));
        }
        let d = match documents::get(conn, id) {
            // A document of a space the caller cannot see: as if gone.
            Ok(d) if !spaces.contains(&d.space_id) => None,
            Ok(d) => Some(DocRef {
                id: d.id,
                title: doc_title(&d),
            }),
            Err(DbError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        };
        let out = d.as_ref().map(|d| DocRef {
            id: d.id,
            title: d.title.clone(),
        });
        docs.insert(id, d);
        Ok(out)
    };

    // Device id → (cards, pages); BTreeMap for a stable order before ranking.
    let mut groups: BTreeMap<i64, (Vec<CodeCardHit>, Vec<CodePageHit>)> = BTreeMap::new();
    let mut carded: HashSet<(i64, i64, i64)> = HashSet::new(); // (device, doc, page)
    for (dev, card) in code_cards::visible_by_key(conn, &key)? {
        if card.document_id.is_some_and(|d| hidden.contains(&d))
            || (guest && crate::lan::mentions_amount(&card.code))
        {
            continue;
        }
        if let (Some(doc), Some(page)) = (card.document_id, card.page_no) {
            carded.insert((dev, doc, page));
        }
        let document = match card.document_id {
            Some(d) => doc_ref(conn, d)?,
            None => None,
        };
        groups
            .entry(dev)
            .or_default()
            .0
            .push(CodeCardHit { card, document });
    }
    let mut other_pages = Vec::new();
    let mut doc_devices: HashMap<i64, Vec<i64>> = HashMap::new();
    for CodePage {
        document_id,
        page_no,
        raw,
        lang,
    } in code_cards::pages_with_key(conn, &key)?
    {
        if hidden.contains(&document_id) {
            continue;
        }
        let Some(document) = doc_ref(conn, document_id)? else {
            continue;
        };
        let devs = match doc_devices.get(&document_id) {
            Some(v) => v.clone(),
            None => {
                let v: Vec<i64> = documents::devices_of(conn, document_id)?
                    .into_iter()
                    .map(|d| d.id)
                    .collect();
                doc_devices.insert(document_id, v.clone());
                v
            }
        };
        let hit = |document: DocRef| CodePageHit {
            document,
            page: page_no,
            raw: raw.clone(),
            lang: lang.clone(),
        };
        if devs.is_empty() {
            other_pages.push(hit(document));
            continue;
        }
        for dev in devs {
            if carded.contains(&(dev, document_id, page_no)) {
                continue;
            }
            groups.entry(dev).or_default().1.push(hit(DocRef {
                id: document.id,
                title: document.title.clone(),
            }));
        }
    }

    let (favs, recent) = personal_boosts(conn, user_id)?;
    let mut out = Vec::with_capacity(groups.len());
    for (dev, (cards, pages)) in groups {
        if cards.is_empty() && pages.is_empty() {
            continue;
        }
        let d = match devices::get(conn, dev) {
            Ok(d) if !spaces.contains(&d.space_id) => continue,
            Ok(d) => d,
            Err(DbError::NotFound(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let brand = match d.brand_id {
            Some(b) => Some(brands::get(conn, b)?.name),
            None => None,
        };
        let favorite = favs.contains(&dev);
        let mut score = 0.0;
        if !cards.is_empty() {
            score += 10.0;
        }
        if cards.iter().any(|c| c.card.status == CardStatus::Confirmed) {
            score += 2.0;
        }
        if !pages.is_empty() {
            score += 1.0;
        }
        if favorite {
            score += 3.0;
        }
        score += recent.get(&dev).copied().unwrap_or(0.0);
        out.push(CodeDeviceGroup {
            device: CodeDevice {
                id: d.id,
                name: d.name,
                brand,
                model: d.model,
                icon_emoji: d.icon_emoji,
                photo_sha256: d.photo_sha256,
            },
            favorite,
            cards,
            pages,
            score,
        });
    }
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                a.device
                    .name
                    .to_lowercase()
                    .cmp(&b.device.name.to_lowercase())
            })
            .then(a.device.id.cmp(&b.device.id))
    });
    out.truncate(MAX_DEVICES);
    Ok(CodeIndex {
        query,
        key: Some(key),
        devices: out,
        other_pages,
    })
}

/// `GET /api/codes/{code}`.
pub async fn code_index(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(code): ApiPath<String>,
) -> Result<Json<CodeIndex>, ApiError> {
    if code.len() > MAX_CODE_QUERY {
        return Err(ApiError::bad_request(format!(
            "the code is too long (at most {MAX_CODE_QUERY} bytes)"
        )));
    }
    let current = user.0.clone();
    Ok(Json(
        db(&state, move |conn| {
            // Guests: everything search leaves out (hidden documents, and
            // links / Paperless documents whose owner text mentions an
            // amount), so a code like "EUR799" cannot tell which of them
            // mention it. Cards whose own code mentions an amount go too.
            let guest = current.via == crate::auth::AuthVia::Lan;
            let hidden = if guest {
                crate::lan::search_exclusions(conn)?
            } else {
                HashSet::new()
            };
            lookup(
                conn,
                current.user.id,
                code,
                &hidden,
                guest,
                &current.spaces.view(),
            )
        })
        .await?,
    ))
}
