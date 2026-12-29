//! Home Assistant coverage, see
//! [`crate::integrations::home_assistant`].
//!
//! Admins: `GET/PUT /api/settings/home-assistant` (address and long-lived
//! access token; the token is write-only, and a new address needs it
//! entered again, as for Paperless-ngx).
//!
//! Editors: `GET /api/home-assistant/coverage` (Home Assistant's devices,
//! each matched to a device here or not, and whether that has a manual),
//! `POST /api/home-assistant/devices/{ha_id}/create` (a device from a Home
//! Assistant device: name, brand, model, area → location),
//! `POST /api/home-assistant/devices/{ha_id}/link` `{device_id}` and
//! `DELETE /api/devices/{id}/home-assistant`.
//!
//! None of these is reader-level, so the home-network guest never
//! reaches them. Home Assistant is only read: nothing is written back.

use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::devices::{self, Device, DeviceInput};
use manualhive_db::integrations::{self as store_int, HA_TOKEN, HomeAssistantSettings};
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::{brands, locations};
use serde::{Deserialize, Serialize};

use super::integrations::{base_or_empty, check_secret, context, find_location, origin};
use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{AdminUser, EditorUser};
use crate::integrations::home_assistant::{self as ha, Candidate, HaDevice, MatchKind, Registry};
use crate::integrations::{Error, Server};

// ---------------------------------------------------------- settings --

#[derive(Debug, Serialize)]
pub struct SettingsView {
    pub url: Option<String>,
    /// Whether an access token is stored (it is never shown).
    pub token_set: bool,
    /// This server's id as the integration sees it.
    pub instance_id: String,
}

fn view(conn: &Connection) -> Result<SettingsView, ApiError> {
    Ok(SettingsView {
        url: store_int::home_assistant(conn)?.url,
        token_set: store_int::secret(conn, HA_TOKEN)?.is_some(),
        instance_id: manualhive_db::settings::get::<String>(
            conn,
            manualhive_db::settings::INSTANCE_ID,
        )?
        .unwrap_or_default(),
    })
}

/// `POST /api/settings/home-assistant/instance-id` (admins): a new random
/// instance id, for a restored backup that runs next to the original
/// server. Home Assistant then sees a new server to add.
pub async fn new_instance_id(
    user: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SettingsView>, ApiError> {
    let out = db(&state, |conn| {
        manualhive_db::settings::new_instance_id(conn)?;
        view(conn)
    })
    .await?;
    tracing::info!(by = %user.user.username, "new instance id");
    Ok(Json(out))
}

/// `GET /api/settings/home-assistant` (admins).
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SettingsView>, ApiError> {
    Ok(Json(db(&state, |conn| view(conn)).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsInput {
    /// `""` removes the server.
    pub url: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub token: Option<String>,
}

/// `PUT /api/settings/home-assistant` (admins). Changing the address (its
/// origin) while a token is stored needs the token again (400
/// `secret_required`): a token meant for one server never goes to another.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SettingsInput>,
) -> Result<Json<SettingsView>, ApiError> {
    let url = match input.url.as_deref() {
        Some(u) => Some(base_or_empty(u, "The Home Assistant address")?),
        None => None,
    };
    check_secret("token", input.token.as_ref())?;
    let token = input.token;
    let out = db(&state, move |conn| {
        let tx = conn.transaction()?;
        let mut s: HomeAssistantSettings = store_int::home_assistant(&tx)?;
        if let Some(u) = url {
            let new = (!u.is_empty()).then_some(u);
            if origin(new.as_deref()) != origin(s.url.as_deref())
                && store_int::secret(&tx, HA_TOKEN)?.is_some()
                && token.is_none()
            {
                return Err(ApiError::bad_request_code(
                    "secret_required",
                    "enter the Home Assistant access token again when changing its address \
                     (or send an empty token to remove it)",
                ));
            }
            s.url = new;
        }
        store_int::set_home_assistant(&tx, &s)?;
        if let Some(t) = token.as_deref() {
            store_int::set_secret(&tx, HA_TOKEN, Some(t))?;
        }
        let v = view(&tx)?;
        tx.commit()?;
        Ok(v)
    })
    .await?;
    tracing::info!(by = %user.user.username, "Home Assistant settings changed");
    Ok(Json(out))
}

/// The configured server (address and token).
pub(super) fn server(conn: &Connection) -> Result<Server, Error> {
    let url = store_int::home_assistant(conn)
        .ok()
        .and_then(|s| s.url)
        .ok_or(Error::NotConfigured(
            "Home Assistant is not set up (Manage → Home Assistant)",
        ))?;
    let token = store_int::secret(conn, HA_TOKEN)
        .ok()
        .flatten()
        .ok_or(Error::NotConfigured(
            "no Home Assistant access token is stored",
        ))?;
    Server::new(&url, token)
}

/// Reads Home Assistant's registries (403 `feature_disabled` with the
/// `integrations` switch off, 409 `not_configured`, 502/504 on failures).
async fn read_registry(state: &AppState, user_id: i64) -> Result<Registry, ApiError> {
    let mut ctx = context(state, user_id).await?;
    ctx.timeout = state.ha_timeout;
    let srv = db(state, |conn| Ok(server(conn)?)).await?;
    Ok(ha::registry(&ctx, &srv, state.ha_max_message).await?)
}

// ---------------------------------------------------------- coverage --

/// One Home Assistant device on the coverage page.
#[derive(Debug, Serialize)]
pub struct CoverageItem {
    #[serde(flatten)]
    pub ha: HaDevice,
    /// The device here it stands for, if any.
    pub device_id: Option<i64>,
    pub device_name: Option<String>,
    /// How it was matched.
    pub matched: Option<MatchKind>,
    /// Manuals and similar documents of that device (not receipts or
    /// warranty papers).
    pub manuals: i64,
    pub has_manual: bool,
}

#[derive(Debug, Serialize)]
pub struct Coverage {
    /// The Home Assistant version reported, if any.
    pub ha_version: Option<String>,
    /// Devices counted (physical and enabled).
    pub total: usize,
    /// Of those, the ones without a manual here ("N HA devices have no
    /// manual").
    pub without_manual: usize,
    /// Services and disabled devices, left out.
    pub ignored: usize,
    /// Registry entries that could not be read.
    pub skipped: usize,
    /// Counted devices, those without a manual first.
    pub devices: Vec<CoverageItem>,
}

fn candidates(
    conn: &Connection,
    spaces: &[i64],
) -> Result<(Vec<Candidate>, HashMap<i64, String>), ApiError> {
    let brand_keys: HashMap<i64, String> = brands::list(conn)?
        .into_iter()
        .map(|b| (b.id, b.normalized))
        .collect();
    let mut names = HashMap::new();
    let list = devices::all(conn)?
        .into_iter()
        .filter(|d| spaces.contains(&d.space_id))
        .map(|d: Device| {
            names.insert(d.id, d.name.clone());
            Candidate {
                id: d.id,
                brand_key: d.brand_id.and_then(|b| brand_keys.get(&b).cloned()),
                model: d.model,
                ha_device_id: d.ha_device_id,
            }
        })
        .collect();
    Ok((list, names))
}

/// Matches every counted Home Assistant device against the library.
fn coverage(conn: &Connection, reg: Registry, spaces: &[i64]) -> Result<Coverage, ApiError> {
    let (lib, names) = candidates(conn, spaces)?;
    let manuals = store_int::manual_counts(conn)?;
    let mut resolved: HashMap<String, Option<String>> = HashMap::new();
    let mut items = Vec::new();
    let mut ignored = 0;
    for d in reg.devices {
        if !d.counts() {
            ignored += 1;
            continue;
        }
        let resolved_key = match d.manufacturer.as_deref() {
            Some(m) => match resolved.get(m) {
                Some(k) => k.clone(),
                None => {
                    let k = brands::resolve(conn, m)?.map(|b| b.normalized);
                    resolved.insert(m.to_owned(), k.clone());
                    k
                }
            },
            None => None,
        };
        let keys = ha::brand_keys(d.manufacturer.as_deref(), resolved_key.as_deref());
        let found = ha::find_match(&d, &keys, &lib);
        let device_id = found.map(|f| f.0);
        let count = device_id
            .and_then(|id| manuals.get(&id).copied())
            .unwrap_or(0);
        items.push(CoverageItem {
            device_name: device_id.and_then(|id| names.get(&id).cloned()),
            matched: found.map(|f| f.1),
            device_id,
            manuals: count,
            has_manual: count > 0,
            ha: d,
        });
    }
    items.sort_by(|a, b| {
        let key = |i: &CoverageItem| {
            (
                i.has_manual,
                i.ha.area.clone().unwrap_or_default().to_lowercase(),
                i.ha.display_name().to_lowercase(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok(Coverage {
        ha_version: reg.ha_version,
        total: items.len(),
        without_manual: items.iter().filter(|i| !i.has_manual).count(),
        ignored,
        skipped: reg.skipped,
        devices: items,
    })
}

/// `GET /api/home-assistant/coverage` (editors): reads Home Assistant's
/// device registry and matches each device (manufacturer + model number or
/// model, through the brand and model normalizers; a stored link first).
pub async fn get_coverage(
    user: EditorUser,
    State(state): State<AppState>,
) -> Result<Json<Coverage>, ApiError> {
    let reg = read_registry(&state, user.user.id).await?;
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| coverage(conn, reg, &view)).await?,
    ))
}

fn ha_id(raw: &str) -> Result<String, ApiError> {
    store_int::valid_ha_id(raw)
        .ok_or_else(|| ApiError::bad_request("invalid Home Assistant device id"))
}

/// The Home Assistant device `id`, read from Home Assistant now (never
/// taken from the client): 404 when it is not in the registry.
async fn ha_device(state: &AppState, user_id: i64, id: &str) -> Result<HaDevice, ApiError> {
    let reg = read_registry(state, user_id).await?;
    reg.devices
        .into_iter()
        .find(|d| d.id == id)
        .ok_or_else(|| ApiError::not_found("Home Assistant has no device with this id"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CreateInput {
    /// A name instead of Home Assistant's.
    pub name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Created {
    pub device: Device,
    /// The location created from the Home Assistant area, if one was.
    pub location_created: Option<String>,
}

/// `POST /api/home-assistant/devices/{ha_id}/create` `{name?}` (editors):
/// a device from a Home Assistant device (its name, manufacturer → brand,
/// model number or model, area → location, created when missing), linked
/// to it. 409 when a device is already linked to it. 201.
pub async fn create_device(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
    ApiJson(input): ApiJson<CreateInput>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let id = ha_id(&raw)?;
    let name = input
        .name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    let space = user.spaces.write_space(None)?;
    let d = ha_device(&state, user.user.id, &id).await?;
    let access = user.spaces.clone();
    let out = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ha_taken(&tx, &access, &d.id, None)?;
        let mut location_created = None;
        let location_id = match d.area.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(area) => Some(match find_location(&tx, space, area)? {
                Some(l) => l,
                None => {
                    let l = locations::create(&tx, space, None, area)?;
                    location_created = Some(l.name.clone());
                    l.id
                }
            }),
            None => None,
        };
        let brand_id = match d
            .manufacturer
            .as_deref()
            .filter(|m| !manualhive_core::normalize_brand(m).is_empty())
        {
            Some(m) => Some(brands::get_or_create(&tx, m)?.id),
            None => None,
        };
        let device = devices::create(
            &tx,
            space,
            &DeviceInput {
                location_id,
                brand_id,
                name: name.unwrap_or_else(|| d.display_name()),
                model: d.best_model(),
                ..Default::default()
            },
        )?;
        store_int::set_device_ha(&tx, device.id, Some(&d.id))?;
        let device = devices::get(&tx, device.id)?;
        tx.commit()?;
        Ok(Created {
            device,
            location_created,
        })
    })
    .await?;
    state.search.notify();
    tracing::info!(by = %user.user.username, device = out.device.id, "device created from Home Assistant");
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkInput {
    pub device_id: i64,
    /// Replace the device's link to another Home Assistant device (without
    /// it, such a link is a 409).
    #[serde(default)]
    pub replace: bool,
}

/// `POST /api/home-assistant/devices/{ha_id}/link` `{device_id}` (editors):
/// records that a device stands for this Home Assistant device (which must
/// exist in Home Assistant's registry). 409 when another device has it,
/// or when the device stands for another Home Assistant device and
/// `replace` is not set.
pub async fn link_device(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
    ApiJson(input): ApiJson<LinkInput>,
) -> Result<Json<Device>, ApiError> {
    let id = ha_id(&raw)?;
    let device_id = input.device_id;
    let replace = input.replace;
    let check = id.clone();
    let access = user.spaces.clone();
    db(&state, move |conn| {
        let existing = devices::get(conn, device_id)?;
        if !access.can_read(existing.space_id) {
            return Err(ApiError::not_found("device not found"));
        }
        access.check_write(existing.space_id)?;
        already_linked(&existing, &check, replace)
    })
    .await?;
    let d = ha_device(&state, user.user.id, &id).await?;
    let access = user.spaces.clone();
    let device = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Checked again: the registry read took time.
        already_linked(&devices::get(&tx, device_id)?, &d.id, replace)?;
        ha_taken(&tx, &access, &d.id, Some(device_id))?;
        store_int::set_device_ha(&tx, device_id, Some(&d.id))?;
        let device = devices::get(&tx, device_id)?;
        tx.commit()?;
        Ok(device)
    })
    .await?;
    tracing::info!(by = %user.user.username, device = device_id, "device linked to Home Assistant");
    Ok(Json(device))
}

/// 409 when another device than `except` already stands for Home
/// Assistant device `ha_id`. A device in a space the caller cannot see is
/// not named (409 `stored_elsewhere`).
fn ha_taken(
    conn: &Connection,
    access: &crate::spaces::SpaceAccess,
    ha_id: &str,
    except: Option<i64>,
) -> Result<(), ApiError> {
    let Some(existing) = store_int::device_for_ha(conn, ha_id)? else {
        return Ok(());
    };
    if Some(existing) == except {
        return Ok(());
    }
    let visible =
        manualhive_db::spaces::of_device(conn, existing)?.is_some_and(|s| access.can_read(s));
    if !visible {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "stored_elsewhere",
            "this Home Assistant device is already linked to a device in a space you cannot see; ask an admin",
        ));
    }
    Err(ApiError::conflict(format!(
        "device {existing} is already linked to this Home Assistant device"
    )))
}

/// 409 when `device` stands for a Home Assistant device other than `ha_id`
/// and the caller did not ask to replace that link.
fn already_linked(device: &Device, ha_id: &str, replace: bool) -> Result<(), ApiError> {
    match device.ha_device_id.as_deref() {
        Some(other) if other != ha_id && !replace => Err(ApiError::conflict(format!(
            "{} is already linked to another Home Assistant device; unlink it first or replace the link",
            device.name
        ))),
        _ => Ok(()),
    }
}

/// `DELETE /api/devices/{id}/home-assistant` (editors): forgets the Home
/// Assistant device of a device.
pub async fn unlink_device(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Device>, ApiError> {
    let device = db(&state, move |conn| {
        store_int::set_device_ha(conn, id, None)?;
        Ok(devices::get(conn, id)?)
    })
    .await?;
    tracing::info!(by = %user.user.username, device = id, "device unlinked from Home Assistant");
    Ok(Json(device))
}
