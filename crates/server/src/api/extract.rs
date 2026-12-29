//! Reviewing the AI's structured extraction: error codes,
//! maintenance intervals and parts the chat model found on a device's
//! manual pages. Editors and admins only; readers and the home network's
//! guests never see a suggestion (these routes are editor-level, so not in
//! [`crate::lan::LAN_READS`]), only what an editor accepted.
//!
//! * `GET /api/devices/{id}/ai/extractions` — the open suggestions of the
//!   device's documents, each with its page, the page's own words it rests
//!   on (`quote`), provenance (model, prompt version, date) and the
//!   `source: "ai"` label. The quote is checked against the page's current
//!   text again (a re-processed page that no longer has it drops the
//!   suggestion), and what the device has already (a card with the same
//!   code, a task with the same title, a part with the same number or
//!   name) is left out. A code whose only card on the device is the
//!   rules' untouched suggestion from the same manual with other words
//!   (the rules may have mis-read the row) is offered as its replacement:
//!   `replaces` names that card.
//! * `POST /api/ai/extractions/{id}/accept` `{generated_at, device_id?,
//!   code?, meaning?, remedy?, replaces?, title?, every?, unit?, name?,
//!   part_number?}` — creates what the editor accepted, with the text they
//!   saw or edited: a confirmed code card on the document page (shown on
//!   every device the manual belongs to; 409 when the manual has a card
//!   for the code already, which is never overwritten, unless `replaces`
//!   names it and it is still the rules' untouched suggestion: it is then
//!   superseded (hidden; re-processing never brings it back), a maintenance task
//!   or a consumable on `device_id` (which must have the manual). 409 when
//!   the suggestion changed since it was shown (`generated_at`) or was
//!   decided already. 201 `{kind, id}`.
//! * `POST /api/ai/extractions/{id}/dismiss` `{generated_at}` — 204.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_core::intervals::Unit;
use manualhive_core::{card_code_key, normalize_model};
use manualhive_db::ai_suggest::{self as store, ExtractKind, Extraction};
use manualhive_db::code_cards::{self, CardStatus};
use manualhive_db::consumables::{self, ConsumableInput};
use manualhive_db::maintenance::{self, TaskInput};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{DbError, ai as aistore, devices, documents, outbound, pages};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::extract;
use crate::ai::grounding::fold;
use crate::auth::EditorUser;

/// A suggestion as the device page shows it to an editor.
#[derive(Debug, Serialize)]
pub struct ExtractionView {
    /// Always `"ai"`: the item was found by the AI, not by the rules.
    pub source: &'static str,
    #[serde(flatten)]
    pub item: Extraction,
    pub document_title: String,
    /// The rules' card this code item would replace (see the module docs).
    pub replaces: Option<ReplacedCard>,
}

/// The rules' card an AI code item would replace.
#[derive(Debug, Serialize)]
pub struct ReplacedCard {
    pub id: i64,
    pub code: String,
    pub meaning: String,
    pub remedy: String,
    pub page_no: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct ExtractionList {
    /// Whether structured extraction is switched on (off: no items).
    pub enabled: bool,
    pub items: Vec<ExtractionView>,
}

fn field<'a>(x: &'a Extraction, key: &str) -> &'a str {
    x.fields.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Whether the device has `x` already (see the module docs); for a code
/// it has none of, or only the rules' card it would replace, `Ok(None)` or
/// `Ok(Some(card))`.
fn device_has<'a>(
    x: &Extraction,
    cards: &'a [code_cards::Card],
    tasks: &[maintenance::Task],
    parts: &[consumables::Consumable],
) -> Result<Option<&'a code_cards::Card>, ()> {
    let has = match x.kind {
        ExtractKind::Code => {
            let key = card_code_key(field(x, "code"));
            let visible: Vec<&code_cards::Card> = cards
                .iter()
                .filter(|c| c.code_key == key && c.status != CardStatus::Hidden)
                .collect();
            return match visible.as_slice() {
                [] => Ok(None),
                [only] if only.document_id == Some(x.document_id) => {
                    extract::replaces(only, &x.fields).map(Some).ok_or(())
                }
                _ => Err(()),
            };
        }
        ExtractKind::Task => {
            let title = fold(field(x, "title"));
            tasks.iter().any(|t| fold(&t.title) == title)
        }
        ExtractKind::Part => {
            let pn = normalize_model(field(x, "part_number"));
            let name = fold(field(x, "name"));
            parts.iter().any(|p| {
                (!pn.is_empty()
                    && p.part_number
                        .as_deref()
                        .is_some_and(|q| normalize_model(q) == pn))
                    || (pn.is_empty() && fold(&p.name) == name)
            })
        }
    };
    if has { Err(()) } else { Ok(None) }
}

fn list_for(conn: &Connection, device_id: i64) -> Result<ExtractionList, ApiError> {
    devices::get(conn, device_id)?;
    // Off (AI or the feature): stored suggestions are not shown either.
    let enabled = outbound::feature_enabled(conn, outbound::AI)?
        && aistore::get_settings(conn)?.feature_on(extract::FEATURE);
    if !enabled {
        return Ok(ExtractionList {
            enabled,
            items: Vec::new(),
        });
    }
    let cards = code_cards::for_device(conn, device_id)?;
    let tasks = maintenance::for_device(conn, device_id)?;
    let parts = consumables::for_device(conn, device_id)?;
    let mut titles = std::collections::HashMap::new();
    let mut items = Vec::new();
    for x in store::open_for_device(conn, device_id)? {
        let page = match pages::get(conn, x.document_id, x.page_no) {
            Ok(p) => p,
            Err(DbError::NotFound(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        if extract::find_quote(&page.text, &x.quote).is_none() {
            continue;
        }
        let Ok(replaces) = device_has(&x, &cards, &tasks, &parts) else {
            continue;
        };
        let replaces = replaces.map(|c| ReplacedCard {
            id: c.id,
            code: c.code.clone(),
            meaning: c.meaning.clone(),
            remedy: c.remedy.clone(),
            page_no: c.page_no,
        });
        let document_title = match titles.get(&x.document_id) {
            Some(t) => String::clone(t),
            None => {
                let d = documents::get(conn, x.document_id)?;
                let t = d.title.unwrap_or(d.original_filename);
                titles.insert(x.document_id, t.clone());
                t
            }
        };
        items.push(ExtractionView {
            source: "ai",
            item: x,
            document_title,
            replaces,
        });
    }
    Ok(ExtractionList { enabled, items })
}

/// `GET /api/devices/{id}/ai/extractions`.
pub async fn list(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<ExtractionList>, ApiError> {
    Ok(Json(db(&state, move |conn| list_for(conn, id)).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptRequest {
    /// The `generated_at` of the suggestion shown.
    generated_at: i64,
    #[serde(default)]
    device_id: Option<i64>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    meaning: Option<String>,
    #[serde(default)]
    remedy: Option<String>,
    /// The rules' card a code replaces (`replaces.id` of the list).
    #[serde(default)]
    replaces: Option<i64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    every: Option<u32>,
    #[serde(default)]
    unit: Option<Unit>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    part_number: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Accepted {
    pub kind: ExtractKind,
    /// The card, task or consumable created.
    pub id: i64,
}

/// The editor's value if given, else the suggestion's.
fn pick(edited: &Option<String>, x: &Extraction, key: &str) -> String {
    edited
        .clone()
        .unwrap_or_else(|| field(x, key).to_owned())
        .trim()
        .to_owned()
}

/// The device a task or part goes to: it must have the suggestion's
/// manual.
fn target_device(
    conn: &Connection,
    device_id: Option<i64>,
    x: &Extraction,
) -> Result<i64, ApiError> {
    let id = device_id
        .ok_or_else(|| ApiError::bad_request("device_id is needed for a task or a part"))?;
    devices::get(conn, id)?;
    let linked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM device_documents WHERE device_id = ?1 AND document_id = ?2)",
        (id, x.document_id),
        |r| r.get(0),
    )?;
    if !linked {
        return Err(ApiError::bad_request(
            "the device does not have the manual this suggestion comes from",
        ));
    }
    Ok(id)
}

fn accept_in(tx: &Connection, id: i64, req: &AcceptRequest, by: i64) -> Result<Accepted, ApiError> {
    let x = store::get_extraction(tx, id)?;
    // Decided or changed suggestions are refused before anything is made.
    if x.status != store::ExtractStatus::Suggested || x.generated_at != req.generated_at {
        store::decide(tx, id, req.generated_at, true, None, Some(by))?;
    }
    let source_key = format!("ai:{id}");
    let result_id = match x.kind {
        ExtractKind::Code => {
            let (code, meaning, remedy) = (
                pick(&req.code, &x, "code"),
                pick(&req.meaning, &x, "meaning"),
                pick(&req.remedy, &x, "remedy"),
            );
            match req.replaces {
                Some(old) => code_cards::replace_with_accepted(
                    tx,
                    old,
                    x.document_id,
                    x.page_no,
                    &code,
                    &meaning,
                    &remedy,
                    &source_key,
                )?,
                None => code_cards::create_accepted(
                    tx,
                    x.document_id,
                    x.page_no,
                    &code,
                    &meaning,
                    &remedy,
                    &source_key,
                )?,
            }
            .id
        }
        ExtractKind::Task => {
            let device = target_device(tx, req.device_id, &x)?;
            let every = req.every.or_else(|| {
                x.fields
                    .get("every")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32)
            });
            let unit = req.unit.or_else(|| Unit::parse(field(&x, "unit")));
            let (Some(every), Some(unit)) = (every, unit) else {
                return Err(ApiError::bad_request(
                    "give the interval (every and unit) for this task",
                ));
            };
            let today = maintenance::today(tx)?;
            let input = TaskInput {
                title: pick(&req.title, &x, "title"),
                every,
                unit,
                next_due: None,
                assignee_id: None,
                document_id: Some(x.document_id),
                page_no: Some(x.page_no),
                notes: None,
            };
            maintenance::create(tx, device, &input, &today, Some(&source_key), Some(by))?.id
        }
        ExtractKind::Part => {
            let device = target_device(tx, req.device_id, &x)?;
            let part_number =
                Some(pick(&req.part_number, &x, "part_number")).filter(|p| !p.is_empty());
            let name = pick(&req.name, &x, "name");
            let have = consumables::for_device(tx, device)?;
            let pn = part_number
                .as_deref()
                .map(normalize_model)
                .filter(|p| !p.is_empty());
            // Same number; without a number, the same name.
            if have.iter().any(|c| match &pn {
                Some(pn) => c
                    .part_number
                    .as_deref()
                    .is_some_and(|q| &normalize_model(q) == pn),
                None => fold(&c.name) == fold(&name),
            }) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "conflict",
                    "the device has this part already",
                ));
            }
            let input = ConsumableInput {
                name,
                part_number,
                quantity: None,
                shop_url: None,
                last_replaced: None,
                interval_days: None,
            };
            consumables::create(tx, device, &input)?.id
        }
    };
    store::decide(tx, id, req.generated_at, true, Some(result_id), Some(by))?;
    Ok(Accepted {
        kind: x.kind,
        id: result_id,
    })
}

/// `POST /api/ai/extractions/{id}/accept`.
pub async fn accept(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<AcceptRequest>,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    let by = user.user.id;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| accept_in(tx, id, &req, by))
    })
    .await?;
    tracing::info!(by = %user.user.username, suggestion = id, kind = ?out.kind, "AI suggestion accepted");
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DismissRequest {
    generated_at: i64,
}

/// `POST /api/ai/extractions/{id}/dismiss`.
pub async fn dismiss(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<DismissRequest>,
) -> Result<StatusCode, ApiError> {
    let by = user.user.id;
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(store::decide(
                tx,
                id,
                req.generated_at,
                false,
                None,
                Some(by),
            )?)
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
