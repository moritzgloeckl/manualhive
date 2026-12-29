//! Notification channels (admins) and personal opt-ins (every user).
//!
//! * `GET /api/notify/channels` — channels; secrets are write-only
//!   (`secret_set` tells whether one is stored).
//! * `POST /api/notify/channels` `{name, kind, enabled?, config, secret?,
//!   events?}` — 201.
//! * `PATCH /api/notify/channels/{id}` `{name?, enabled?, config?, secret?,
//!   events?}` — `secret: null` clears it, a missing `secret` keeps it.
//! * `DELETE /api/notify/channels/{id}` — 204.
//! * `POST /api/notify/channels/{id}/test` `{to?}` — sends a test message
//!   now: `{ok, error}`.
//! * `GET /api/notify/deliveries?limit=&channel=` — recent messages.
//! * `GET /api/notify/me` — enabled personal channels with my opt-in.
//! * `PUT /api/notify/me/{channel}` `{address?}` — opt in or change the
//!   address (the new state); `DELETE` — opt out, 204.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_db::notify::{
    self, Channel, ChannelUpdate, Delivery, Kind, NewChannel, UserChannel,
};
use manualhive_db::outbound::{self, NOTIFICATIONS};
use manualhive_db::settings;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, CurrentUser};
use crate::notify::{self as sched, send::Target};

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::bad_request(msg)
}

/// An optional JSON body: nothing (or whitespace) is the default.
fn optional_body<T: Default + serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        Ok(T::default())
    } else {
        serde_json::from_slice(body).map_err(|e| bad(e.to_string()))
    }
}

/// `Some(None)` for an explicit `null`, `None` when the field is missing.
fn double<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

pub async fn list(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Channel>>, ApiError> {
    Ok(Json(db(&state, |conn| Ok(notify::list(conn)?)).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInput {
    pub name: String,
    pub kind: Kind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub config: Map<String, Value>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub events: Option<Vec<String>>,
}

fn yes() -> bool {
    true
}

fn check_secret(kind: Kind, secret: Option<&str>) -> Result<(), ApiError> {
    match secret {
        Some(s) => sched::validate_secret(kind, s).map_err(bad),
        None => match sched::required_secret(kind) {
            Some(what) => Err(bad(format!("{what} is required"))),
            None => Ok(()),
        },
    }
}

pub async fn create(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<ChannelInput>,
) -> Result<(StatusCode, Json<Channel>), ApiError> {
    let config = sched::validate_config(input.kind, &input.config).map_err(bad)?;
    check_secret(input.kind, input.secret.as_deref())?;
    let by = user.user.id;
    let c = db(&state, move |conn| {
        Ok(notify::create(
            conn,
            &NewChannel {
                name: input.name,
                kind: input.kind,
                enabled: input.enabled,
                config,
                secret: input.secret,
                events: input.events,
            },
            Some(by),
        )?)
    })
    .await?;
    tracing::info!(
        channel = c.id,
        kind = c.kind.as_str(),
        "notification channel added"
    );
    Ok((StatusCode::CREATED, Json(c)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub config: Option<Map<String, Value>>,
    #[serde(deserialize_with = "double")]
    pub secret: Option<Option<String>>,
    pub events: Option<Vec<String>>,
}

pub async fn update(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(p): ApiJson<ChannelPatch>,
) -> Result<Json<Channel>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                let current = notify::get(tx, id)?;
                let config = p
                    .config
                    .as_ref()
                    .map(|c| sched::validate_config(current.kind, c))
                    .transpose()
                    .map_err(bad)?;
                if let Some(secret) = &p.secret {
                    check_secret(current.kind, secret.as_deref())?;
                }
                // The stored secret was entered for one server: never send it
                // to another one without the admin typing it again.
                if let Some(new) = &config
                    && current.secret_set
                    && p.secret.is_none()
                    && secret_host(&current.config) != secret_host(new)
                {
                    return Err(ApiError::bad_request(
                        "The server address changed: enter the secret again (or clear it).",
                    ));
                }
                Ok(notify::update(
                    tx,
                    id,
                    &ChannelUpdate {
                        name: p.name,
                        enabled: p.enabled,
                        config,
                        secret: p.secret,
                        events: p.events,
                    },
                )?)
            })
        })
        .await?,
    ))
}

/// Where a channel's secret is sent: the SMTP host and port, or the origin
/// (scheme, host, port) of the URL.
fn secret_host(config: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let get = |k: &str| config.get(k);
    if let Some(host) = get("host").and_then(|v| v.as_str()) {
        let port = get("port").map(ToString::to_string).unwrap_or_default();
        return Some(format!("smtp:{}:{port}", host.to_ascii_lowercase()));
    }
    let url = get("url").and_then(|v| v.as_str())?;
    reqwest::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

pub async fn delete(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(notify::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestInput {
    /// E-mail address (email channels) or ntfy topic to send the test to.
    pub to: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub error: Option<String>,
}

/// `POST /api/notify/channels/{id}/test`: sends now, waits for the answer.
/// An e-mail test goes to `to`, else to the admin's own opt-in address.
pub async fn test(
    user: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    body: axum::body::Bytes,
) -> Result<Json<TestResult>, ApiError> {
    let input: TestInput = optional_body(&body)?;
    let uid = user.user.id;
    let (target, destination, base) = db(&state, move |conn| {
        if !outbound::feature_enabled(conn, NOTIFICATIONS)? {
            return Err(ApiError::conflict(
                "Notifications are switched off (Settings → Internet access).",
            ));
        }
        let c = notify::get(conn, id)?;
        let secret = notify::secret(conn, id)?;
        let to = input.to.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let destination = match c.kind {
            Kind::Email => {
                let own = notify::user_channels(conn, uid)?
                    .into_iter()
                    .find(|u| u.channel_id == id)
                    .and_then(|u| u.address);
                let to = to
                    .map(str::to_owned)
                    .or(own)
                    .ok_or_else(|| bad("Enter the e-mail address to send the test to."))?;
                sched::validate_address(Kind::Email, Some(&to)).map_err(bad)?;
                to
            }
            Kind::Ntfy => {
                sched::validate_address(Kind::Ntfy, to).map_err(bad)?;
                to.unwrap_or_default().to_owned()
            }
            _ => {
                if to.is_some() {
                    return Err(bad("this channel has no personal address"));
                }
                String::new()
            }
        };
        let base: Option<String> = settings::get(conn, "public_base_url")?;
        Ok((
            Target {
                kind: c.kind,
                config: c.config,
                secret,
            },
            destination,
            base,
        ))
    })
    .await?;
    let r = sched::send_test(state.db.clone(), uid, target, destination, base).await;
    tracing::info!(channel = id, ok = r.is_ok(), "notification test sent");
    Ok(Json(TestResult {
        ok: r.is_ok(),
        error: r.err(),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryParams {
    pub limit: Option<usize>,
    pub channel: Option<i64>,
}

pub async fn deliveries(
    _: AdminUser,
    State(state): State<AppState>,
    query: Result<Query<DeliveryParams>, QueryRejection>,
) -> Result<Json<Vec<Delivery>>, ApiError> {
    let Query(p) = query.map_err(|e| bad(e.body_text()))?;
    let limit = p.limit.unwrap_or(50);
    if limit == 0 || limit > 500 {
        return Err(bad("limit must be between 1 and 500"));
    }
    Ok(Json(
        db(&state, move |conn| {
            Ok(notify::recent(conn, limit, p.channel)?)
        })
        .await?,
    ))
}

pub async fn my_channels(
    user: CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<UserChannel>>, ApiError> {
    let uid = user.user.id;
    Ok(Json(
        db(&state, move |conn| Ok(notify::user_channels(conn, uid)?)).await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OptIn {
    pub address: Option<String>,
}

pub async fn subscribe(
    user: CurrentUser,
    State(state): State<AppState>,
    ApiPath(channel): ApiPath<i64>,
    body: axum::body::Bytes,
) -> Result<Json<UserChannel>, ApiError> {
    let uid = user.user.id;
    let input: OptIn = optional_body(&body)?;
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                let c = notify::user_channel(tx, uid, channel)?;
                let address =
                    sched::validate_address(c.kind, input.address.as_deref()).map_err(bad)?;
                Ok(notify::subscribe(tx, uid, channel, address.as_deref())?)
            })
        })
        .await?,
    ))
}

pub async fn unsubscribe(
    user: CurrentUser,
    State(state): State<AppState>,
    ApiPath(channel): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let uid = user.user.id;
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(notify::unsubscribe(tx, uid, channel)?))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
