//! Home Assistant: the coverage dashboard reads Home Assistant's
//! device registry and shows which of its devices have no manual here.
//!
//! The registry is read over Home Assistant's WebSocket API, the only
//! documented way to list it: `auth_required` → `auth` (the admin's
//! long-lived access token) → `auth_ok`, then `config/device_registry/list`
//! and `config/area_registry/list`. These commands are not part of a
//! versioned contract, so everything here is tolerant: unknown fields and
//! unknown message types are skipped, missing fields are `None`, the Home
//! Assistant version is logged, and every message is capped in size
//! ([`MAX_MESSAGE_BYTES`]), the session in time and in messages.
//!
//! The connection follows the rules of [`crate::fetch`] for an
//! admin-configured server: the host is resolved and every
//! address checked ([`crate::fetch::vetted_addrs`]; the configured origin
//! may be on the home network, metadata and other never-allowed ranges stay
//! refused), the vetted address is the one connected to, a redirect answer
//! to the upgrade is an error (it is never followed: the token only goes to
//! the configured origin), and the session is written to the outbound
//! ledger under the `integrations` switch. TLS (`https://` → `wss://`) uses
//! rustls with the system's roots, as e-mail import does.
//!
//! Manual Hive never writes to Home Assistant: the only commands sent are
//! the two list commands above.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use futures_util::{SinkExt, StreamExt};
use manualhive_core::{models_match, normalize_brand, normalize_model};
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{self, Message, protocol::WebSocketConfig};

use super::{Ctx, Error, Server};
use crate::fetch::{self, FetchError, Hop};

/// Largest single WebSocket message read (a registry of a few thousand
/// devices is well below this).
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// Most messages read in one session (events or answers we did not ask
/// for are skipped, but not forever).
const MAX_MESSAGES: usize = 200;
/// Most devices kept from the registry.
pub const MAX_DEVICES: usize = 10_000;
/// Longest text kept from a registry field.
const MAX_FIELD: usize = 200;

const DEVICES_ID: u64 = 1;
const AREAS_ID: u64 = 2;

/// One entry of Home Assistant's device registry, as far as the coverage
/// page needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HaDevice {
    /// The registry's device id.
    pub id: String,
    /// The user's name for it, else the integration's.
    pub name: Option<String>,
    pub manufacturer: Option<String>,
    /// The model name.
    pub model: Option<String>,
    /// The model number (Home Assistant 2024.8+; often the better key).
    pub model_id: Option<String>,
    /// The area's name.
    pub area: Option<String>,
    /// A service rather than a physical device (`entry_type: service`:
    /// weather forecasts, the Supervisor, …).
    pub service: bool,
    /// Disabled in Home Assistant.
    pub disabled: bool,
}

impl HaDevice {
    /// Whether the coverage page counts it: a physical, enabled device.
    pub fn counts(&self) -> bool {
        !self.service && !self.disabled
    }

    /// The model to store on a device made from it: the model number when
    /// there is one, else the model name.
    pub fn best_model(&self) -> Option<String> {
        self.model_id.clone().or_else(|| self.model.clone())
    }

    /// A name for a device made from it.
    pub fn display_name(&self) -> String {
        if let Some(n) = &self.name {
            return n.clone();
        }
        let model = self.best_model();
        let parts: Vec<&str> = [self.manufacturer.as_deref(), model.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let joined = parts.join(" ");
        if joined.trim().is_empty() {
            "Home Assistant device".to_owned()
        } else {
            joined
        }
    }
}

/// What a session read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// The version Home Assistant reported (`ha_version`), if any.
    pub ha_version: Option<String>,
    pub devices: Vec<HaDevice>,
    /// Entries left out (no usable id, or beyond [`MAX_DEVICES`]).
    pub skipped: usize,
}

/// The WebSocket URL of a configured server: `http(s)://host[:port]/prefix`
/// → `ws(s)://host[:port]/prefix/api/websocket`.
pub fn websocket_url(srv: &Server) -> Result<Url, Error> {
    let mut url = srv.url("/api/websocket", &[])?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => {
            return Err(Error::NotConfigured(
                "the Home Assistant address is invalid",
            ));
        }
    };
    url.set_scheme(scheme)
        .map_err(|()| Error::NotConfigured("the Home Assistant address is invalid"))?;
    Ok(url)
}

/// Why a session failed (before scrubbing).
#[derive(Debug)]
enum Failure {
    Fetch(FetchError, String),
    Upstream(String),
}

impl Failure {
    fn upstream(msg: impl Into<String>) -> Failure {
        Failure::Upstream(msg.into())
    }
}

/// Session state the ledger entry is made from.
#[derive(Debug, Default)]
struct Progress {
    upgraded: bool,
    bytes: u64,
}

/// Reads the device and area registries (see the module docs). `max_message`
/// is the largest message accepted ([`MAX_MESSAGE_BYTES`] outside tests).
pub async fn registry(ctx: &Ctx, srv: &Server, max_message: usize) -> Result<Registry, Error> {
    let url = websocket_url(srv)?;
    let started = Instant::now();
    let started_ms = manualhive_db::now_ms();
    let mut progress = Progress::default();
    let res = match tokio::time::timeout(
        ctx.timeout,
        session(ctx, srv, &url, max_message, &mut progress),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => Err(Failure::Fetch(
            FetchError::Timeout,
            format!(
                "Home Assistant did not answer within {} s",
                ctx.timeout.as_secs()
            ),
        )),
    };
    let error = match &res {
        Ok(_) => None,
        Err(Failure::Fetch(_, m) | Failure::Upstream(m)) => Some(srv.scrub(m, Some(&url))),
    };
    // A refused address never left the host: nothing to log (as in fetch).
    let refused_literal = matches!(&res, Err(Failure::Fetch(FetchError::Blocked(_), _)))
        && !matches!(url.host(), Some(url::Host::Domain(_)));
    if !refused_literal {
        ctx.ledger()
            .log(Hop {
                method: "GET",
                url: &url,
                started,
                started_ms,
                status: progress.upgraded.then_some(101),
                bytes: Some(progress.bytes),
                error: error.clone(),
            })
            .await;
    }
    match res {
        Ok(reg) => {
            tracing::info!(
                ha_version = reg.ha_version.as_deref().unwrap_or("unknown"),
                devices = reg.devices.len(),
                skipped = reg.skipped,
                "Home Assistant device registry read"
            );
            Ok(reg)
        }
        Err(Failure::Fetch(f, _)) => Err(Error::Fetch(f, error.unwrap_or_default())),
        Err(Failure::Upstream(_)) => Err(Error::Upstream(error.unwrap_or_default())),
    }
}

async fn session(
    ctx: &Ctx,
    srv: &Server,
    url: &Url,
    max_message: usize,
    progress: &mut Progress,
) -> Result<Registry, Failure> {
    // Only the configured origin is ever contacted (no redirects), so it
    // may be on the home network; `check` still refuses metadata,
    // multicast and other never-allowed addresses.
    let addrs = fetch::vetted_addrs(url, true, ctx.check)
        .await
        .map_err(|e| {
            let m = e.to_string();
            Failure::Fetch(e, m)
        })?;
    let mut tcp = None;
    let mut last_err = String::new();
    for addr in &addrs {
        match tokio::time::timeout(fetch::CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                tcp = Some(s);
                break;
            }
            Ok(Err(e)) => last_err = format!("cannot connect to Home Assistant: {e}"),
            Err(_) => last_err = "connecting to Home Assistant timed out".to_owned(),
        }
    }
    let tcp = tcp.ok_or_else(|| Failure::upstream(last_err))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message));
    if url.scheme() == "wss" {
        let host = url.host_str().unwrap_or("").trim_matches(['[', ']']);
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| Failure::upstream(format!("{host} is not a valid server name")))?;
        let tls_config = crate::sources::email::tls_config().map_err(Failure::upstream)?;
        let tls = tokio_rustls::TlsConnector::from(tls_config)
            .connect(name, tcp)
            .await
            .map_err(|e| Failure::upstream(format!("the TLS handshake failed: {e}")))?;
        talk(tls, srv, url, config, progress).await
    } else {
        talk(tcp, srv, url, config, progress).await
    }
}

/// Reads JSON objects from the socket; arrays (coalesced messages) are
/// split, anything else (non-JSON text, binary) is skipped.
struct Reader<S> {
    ws: tokio_tungstenite::WebSocketStream<S>,
    pending: VecDeque<Value>,
    read: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Reader<S> {
    async fn next(&mut self, progress: &mut Progress, limit: usize) -> Result<Value, Failure> {
        loop {
            if let Some(v) = self.pending.pop_front() {
                return Ok(v);
            }
            self.read += 1;
            if self.read > MAX_MESSAGES {
                return Err(Failure::upstream(
                    "Home Assistant sent too many messages without answering",
                ));
            }
            let msg = match self.ws.next().await {
                None => return Err(Failure::upstream("Home Assistant closed the connection")),
                Some(Err(tungstenite::Error::Capacity(_))) => {
                    return Err(Failure::Fetch(
                        FetchError::TooLarge(limit as u64),
                        format!(
                            "Home Assistant sent a message larger than {} KiB; refused",
                            limit / 1024
                        ),
                    ));
                }
                Some(Err(e)) => {
                    return Err(Failure::upstream(format!(
                        "the Home Assistant connection failed: {e}"
                    )));
                }
                Some(Ok(m)) => m,
            };
            match msg {
                Message::Text(t) => {
                    progress.bytes += t.len() as u64;
                    match serde_json::from_str::<Value>(t.as_str()) {
                        Ok(Value::Object(o)) => return Ok(Value::Object(o)),
                        Ok(Value::Array(items)) => self
                            .pending
                            .extend(items.into_iter().filter(Value::is_object)),
                        _ => {}
                    }
                }
                Message::Binary(b) => progress.bytes += b.len() as u64,
                Message::Close(_) => {
                    return Err(Failure::upstream("Home Assistant closed the connection"));
                }
                _ => {}
            }
        }
    }

    async fn send(&mut self, v: Value) -> Result<(), Failure> {
        self.ws
            .send(Message::text(v.to_string()))
            .await
            .map_err(|e| Failure::upstream(format!("the Home Assistant connection failed: {e}")))
    }
}

fn kind(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or("")
}

fn version(v: &Value) -> Option<String> {
    super::text(v, "ha_version").map(|s| cut(&s, 40))
}

async fn talk<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    srv: &Server,
    url: &Url,
    config: WebSocketConfig,
    progress: &mut Progress,
) -> Result<Registry, Failure> {
    let (ws, _response) =
        tokio_tungstenite::client_async_with_config(url.as_str(), stream, Some(config))
            .await
            .map_err(|e| match e {
                tungstenite::Error::Http(r) => Failure::upstream(format!(
                    "Home Assistant answered {} instead of opening the WebSocket \
                     (redirects are not followed; check the address)",
                    r.status()
                )),
                other => Failure::upstream(format!(
                    "the WebSocket handshake with Home Assistant failed: {other}"
                )),
            })?;
    progress.upgraded = true;
    let limit = config.max_message_size.unwrap_or(MAX_MESSAGE_BYTES);
    let mut r = Reader {
        ws,
        pending: VecDeque::new(),
        read: 0,
    };
    // auth_required (anything else before it is skipped).
    let (mut ha_version, signed_in) = loop {
        let v = r.next(progress, limit).await?;
        match kind(&v) {
            "auth_required" => break (version(&v), false),
            "auth_ok" => break (version(&v), true),
            "auth_invalid" => return Err(auth_invalid(&v)),
            _ => {}
        }
    };
    if !signed_in {
        r.send(json!({"type": "auth", "access_token": srv.secret}))
            .await?;
        loop {
            let v = r.next(progress, limit).await?;
            match kind(&v) {
                "auth_ok" => {
                    ha_version = version(&v).or(ha_version);
                    break;
                }
                "auth_invalid" => return Err(auth_invalid(&v)),
                _ => {}
            }
        }
    }
    r.send(json!({"id": DEVICES_ID, "type": "config/device_registry/list"}))
        .await?;
    r.send(json!({"id": AREAS_ID, "type": "config/area_registry/list"}))
        .await?;
    let mut devices: Option<Value> = None;
    let mut areas: Option<Value> = None;
    while devices.is_none() || areas.is_none() {
        let v = r.next(progress, limit).await?;
        if kind(&v) != "result" {
            continue;
        }
        let id = v.get("id").and_then(Value::as_u64);
        let ok = v.get("success").and_then(Value::as_bool).unwrap_or(false);
        let result = v.get("result").cloned().unwrap_or(Value::Null);
        match id {
            Some(DEVICES_ID) if ok => devices = Some(result),
            Some(DEVICES_ID) => {
                let why = v
                    .get("error")
                    .and_then(|e| super::text(e, "message"))
                    .unwrap_or_else(|| "no reason given".into());
                return Err(Failure::upstream(format!(
                    "Home Assistant refused to list its devices: {}",
                    cut(&why, 200)
                )));
            }
            // Areas only name locations: a failure leaves them empty.
            Some(AREAS_ID) => areas = Some(if ok { result } else { Value::Null }),
            _ => {}
        }
    }
    let _ = r.ws.close(None).await;
    let areas = area_names(areas.as_ref().unwrap_or(&Value::Null));
    let (devices, skipped) = parse_devices(devices.as_ref().unwrap_or(&Value::Null), &areas);
    Ok(Registry {
        ha_version,
        devices,
        skipped,
    })
}

fn auth_invalid(v: &Value) -> Failure {
    let why = super::text(v, "message").unwrap_or_else(|| "no reason given".into());
    Failure::upstream(format!(
        "Home Assistant refused the access token (auth_invalid: {}); create a new \
         long-lived access token in your Home Assistant profile",
        cut(&why, 200)
    ))
}

/// At most [`MAX_FIELD`] characters (or `max`), on a character boundary.
fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn field(v: &Value, key: &str) -> Option<String> {
    super::text(v, key).map(|s| cut(&s, MAX_FIELD))
}

/// `area_id` → name, from `config/area_registry/list`.
fn area_names(v: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for a in v.as_array().into_iter().flatten() {
        if let (Some(id), Some(name)) = (field(a, "area_id"), field(a, "name")) {
            out.insert(id, name);
        }
    }
    out
}

/// The devices of a `config/device_registry/list` result (tolerant: unknown
/// fields ignored, wrong types read as missing, entries without a usable
/// `id` skipped); the count of skipped entries.
pub fn parse_devices(v: &Value, areas: &HashMap<String, String>) -> (Vec<HaDevice>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0;
    let Some(list) = v.as_array() else {
        return (out, 0);
    };
    for d in list {
        let Some(id) = d
            .get("id")
            .and_then(Value::as_str)
            .and_then(manualhive_db::integrations::valid_ha_id)
        else {
            skipped += 1;
            continue;
        };
        if out.len() >= MAX_DEVICES {
            skipped += 1;
            continue;
        }
        let area = field(d, "area_id").and_then(|a| areas.get(&a).cloned());
        out.push(HaDevice {
            id,
            name: field(d, "name_by_user").or_else(|| field(d, "name")),
            manufacturer: field(d, "manufacturer"),
            model: field(d, "model"),
            model_id: field(d, "model_id"),
            area,
            service: d.get("entry_type").and_then(Value::as_str) == Some("service"),
            disabled: d.get("disabled_by").is_some_and(|x| !x.is_null()),
        });
    }
    (out, skipped)
}

// ---------------------------------------------------------- matching --

/// A device of the library as the matcher sees it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: i64,
    /// The brand's comparison key ([`normalize_brand`]).
    pub brand_key: Option<String>,
    pub model: Option<String>,
    /// The Home Assistant device it is linked to.
    pub ha_device_id: Option<String>,
}

/// How a Home Assistant device was matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    /// The device stores this Home Assistant device id.
    Linked,
    /// Same brand and model (after normalization).
    Model,
}

/// The model strings of a Home Assistant device worth comparing: the model
/// number, the model name, and a code in parentheses in the name
/// ("Series 8 dishwasher (SMV8YCX03E)").
fn model_keys(ha: &HaDevice) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in [ha.model_id.as_deref(), ha.model.as_deref()]
        .into_iter()
        .flatten()
    {
        out.push(m.to_owned());
        if let (Some(a), Some(b)) = (m.find('('), m.rfind(')'))
            && a < b
        {
            out.push(m[a + 1..b].to_owned());
        }
    }
    out.retain(|m| !normalize_model(m).is_empty());
    out
}

/// The library device a Home Assistant device stands for: the one linked
/// to it, else the first (lowest id) with the same brand (`brand_keys`: the
/// manufacturer's key and that of the brand it resolves to, aliases
/// included) and model that is not linked to another Home Assistant device.
pub fn find_match(
    ha: &HaDevice,
    brand_keys: &[String],
    devices: &[Candidate],
) -> Option<(i64, MatchKind)> {
    if let Some(d) = devices
        .iter()
        .find(|d| d.ha_device_id.as_deref() == Some(ha.id.as_str()))
    {
        return Some((d.id, MatchKind::Linked));
    }
    if brand_keys.is_empty() {
        return None;
    }
    let models = model_keys(ha);
    devices
        .iter()
        .filter(|d| d.ha_device_id.is_none())
        .filter(|d| d.brand_key.as_ref().is_some_and(|k| brand_keys.contains(k)))
        .filter(|d| {
            d.model
                .as_deref()
                .is_some_and(|m| models.iter().any(|h| models_match(m, h)))
        })
        .min_by_key(|d| d.id)
        .map(|d| (d.id, MatchKind::Model))
}

/// The brand keys of a manufacturer: its own normalized form, plus the
/// normalized form of the brand it resolves to (`resolved`).
pub fn brand_keys(manufacturer: Option<&str>, resolved: Option<&str>) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(m) = manufacturer {
        let k = normalize_brand(m);
        if !k.is_empty() {
            keys.push(k);
        }
    }
    if let Some(r) = resolved
        && !keys.iter().any(|k| k == r)
    {
        keys.push(r.to_owned());
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, manufacturer: &str, model: Option<&str>, model_id: Option<&str>) -> HaDevice {
        HaDevice {
            id: id.into(),
            name: None,
            manufacturer: Some(manufacturer.into()),
            model: model.map(Into::into),
            model_id: model_id.map(Into::into),
            area: None,
            service: false,
            disabled: false,
        }
    }

    #[test]
    fn urls() {
        let srv = Server::new("http://ha.lan:8123/", "t".into()).unwrap();
        assert_eq!(
            websocket_url(&srv).unwrap().as_str(),
            "ws://ha.lan:8123/api/websocket"
        );
        let srv = Server::new("https://example.org/ha", "t".into()).unwrap();
        assert_eq!(
            websocket_url(&srv).unwrap().as_str(),
            "wss://example.org/ha/api/websocket"
        );
    }

    #[test]
    fn tolerant_parsing() {
        let areas = area_names(&json!([
            {"area_id": "kitchen", "name": "Kitchen", "floor_id": null, "new": [1]},
            {"area_id": 5},
            "junk"
        ]));
        let (list, skipped) = parse_devices(
            &json!([
                {"id": "a1", "manufacturer": "Bosch", "model": "Dishwasher", "model_id": "SMV8YCX03E",
                 "area_id": "kitchen", "name": "Dishwasher", "name_by_user": null,
                 "some_future_field": {"x": 1}, "labels": []},
                {"id": "a2", "manufacturer": 7, "model": ["x"], "entry_type": "service"},
                {"id": "a3", "disabled_by": "user", "name_by_user": "Old fridge", "name": "Fridge"},
                {"no_id": true},
                {"id": "has space"},
                42
            ]),
            &areas,
        );
        assert_eq!(skipped, 3);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].area.as_deref(), Some("Kitchen"));
        assert_eq!(list[0].best_model().as_deref(), Some("SMV8YCX03E"));
        assert!(list[0].counts());
        assert_eq!(list[1].manufacturer, None);
        assert!(list[1].service && !list[1].counts());
        assert_eq!(list[2].name.as_deref(), Some("Old fridge"));
        assert!(list[2].disabled);
        assert_eq!(list[1].display_name(), "Home Assistant device");
        assert_eq!(parse_devices(&json!({"not": "a list"}), &areas).0.len(), 0);
    }

    #[test]
    fn matching() {
        let lib = vec![
            Candidate {
                id: 3,
                brand_key: Some("bosch".into()),
                model: Some("SMV 8YCX03E".into()),
                ha_device_id: None,
            },
            Candidate {
                id: 4,
                brand_key: Some("miele".into()),
                model: Some("G 7000".into()),
                ha_device_id: Some("linked-1".into()),
            },
        ];
        let keys = brand_keys(Some("BSH Hausgeräte GmbH"), Some("bosch"));
        assert!(keys.contains(&"bosch".to_owned()));
        // Model number.
        let d = dev("x", "Bosch", Some("Dishwasher"), Some("SMV8YCX03E"));
        assert_eq!(
            find_match(&d, &brand_keys(Some("Bosch"), None), &lib),
            Some((3, MatchKind::Model))
        );
        // A code in parentheses in the model name.
        let d = dev(
            "x",
            "Robert Bosch GmbH",
            Some("Series 8 (SMV8YCX03E)"),
            None,
        );
        assert_eq!(
            find_match(&d, &brand_keys(d.manufacturer.as_deref(), None), &lib),
            Some((3, MatchKind::Model))
        );
        // Another brand, or no model: no match.
        let d = dev("x", "Siemens", None, Some("SMV8YCX03E"));
        assert_eq!(
            find_match(&d, &brand_keys(Some("Siemens"), None), &lib),
            None
        );
        let d = dev("x", "Bosch", None, None);
        assert_eq!(find_match(&d, &brand_keys(Some("Bosch"), None), &lib), None);
        // Linked wins; a device linked to another HA device is not matched
        // by model.
        let d = dev("linked-1", "Nobody", None, None);
        assert_eq!(find_match(&d, &[], &lib), Some((4, MatchKind::Linked)));
        let d = dev("other", "Miele", Some("G7000"), None);
        assert_eq!(find_match(&d, &brand_keys(Some("Miele"), None), &lib), None);
    }
}
